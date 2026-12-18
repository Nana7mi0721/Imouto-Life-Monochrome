//! Decode media-manifest images with the same `image` decoder the runtime uses.
//!
//! The output is a `WOLFRAW1` header followed by little-endian `u32` width and
//! height, then tightly packed RGBA8 pixels. Packagers use this to avoid
//! cross-language JPEG IDCT differences.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use wolf_format::media_pack::validate_path;
use wolf_game::assets::{MAX_DECODE_ALLOC_BYTES, MAX_DECODE_PIXELS, MAX_DIMENSION};

const MAGIC: &[u8; 8] = b"WOLFRAW1";
const HEADER_LEN: usize = 16;
const USAGE: &str = "\
usage: media-raw --root DIR --list FILE --out-dir DIR

  --root DIR     unpacked data root
  --list FILE    UTF-8 newline-separated manifest of relative POSIX paths
  --out-dir DIR  destination for <relative path>.rgba dumps
";

struct Args {
    root: PathBuf,
    list: PathBuf,
    out_dir: PathBuf,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("media-raw: {error}");
        process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let Some(args) = parse_args()? else {
        print!("{USAGE}");
        return Ok(());
    };
    let entries = read_manifest(&args.list)?;
    let root = fs::canonicalize(&args.root)
        .map_err(|error| format!("cannot resolve root {}: {error}", args.root.display()))?;
    let root_metadata = fs::metadata(&root)
        .map_err(|error| format!("cannot inspect root {}: {error}", root.display()))?;
    if !root_metadata.is_dir() {
        return Err(format!("root {} is not a directory", root.display()));
    }
    fs::create_dir_all(&args.out_dir)
        .map_err(|error| format!("cannot create out-dir {}: {error}", args.out_dir.display()))?;

    decode_many(&root, &args.out_dir, &entries)?;
    println!(
        "media-raw: decoded {} image(s) into {}",
        entries.len(),
        args.out_dir.display()
    );
    Ok(())
}

/// Decode `entries` with a small fixed worker pool.
///
/// Each worker reserves one manifest index at a time, so the output files are
/// still written exactly once. Results are stored by manifest index and the
/// first failure in manifest order is reported, making the diagnostic stable
/// even when later files finish first.
fn decode_many(root: &Path, out_dir: &Path, entries: &[String]) -> Result<(), String> {
    let workers = parallelism_for(entries.len());
    if workers == 0 {
        return Ok(());
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Result<(), String>>>> =
        Mutex::new((0..entries.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(relative) = entries.get(index) else {
                    break;
                };
                let result = decode_one(root, out_dir, relative);
                let mut slots = results
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                slots[index] = Some(result);
            });
        }
    });
    let slots = results
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for result in slots.into_iter().flatten() {
        result?;
    }
    Ok(())
}

/// Worker count for `entry_count`, capped so a cold pack does not oversubscribe
/// memory bandwidth or the decoder's allocator.
fn parallelism_for(entry_count: usize) -> usize {
    let available = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    parallelism_with(entry_count, available)
}

fn parallelism_with(entry_count: usize, available: usize) -> usize {
    const MAX_WORKERS: usize = 8;
    entry_count.min(available.clamp(1, MAX_WORKERS))
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut root = None;
    let mut list = None;
    let mut out_dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "-h" | "--help" => return Ok(None),
            "--root" => set_once(&mut root, take_value(&mut args, "--root")?, "--root")?,
            "--list" => set_once(&mut list, take_value(&mut args, "--list")?, "--list")?,
            "--out-dir" => set_once(
                &mut out_dir,
                take_value(&mut args, "--out-dir")?,
                "--out-dir",
            )?,
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
    }
    Ok(Some(Args {
        root: required(root, "--root")?,
        list: required(list, "--list")?,
        out_dir: required(out_dir, "--out-dir")?,
    }))
}

fn take_value(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String, String> {
    args.next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{option} needs a value"))
}

fn set_once(slot: &mut Option<String>, value: String, option: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("{option} was given more than once"));
    }
    *slot = Some(value);
    Ok(())
}

fn required(value: Option<String>, option: &str) -> Result<PathBuf, String> {
    value
        .map(PathBuf::from)
        .ok_or_else(|| format!("{option} is required\n{USAGE}"))
}

fn read_manifest(path: &Path) -> Result<Vec<String>, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("cannot read manifest {}: {error}", path.display()))?;
    let text = String::from_utf8(bytes).map_err(|error| {
        format!(
            "manifest {} is not valid UTF-8 (invalid byte at offset {})",
            path.display(),
            error.utf8_error().valid_up_to()
        )
    })?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut entries = Vec::new();
    let mut seen: HashMap<String, (String, usize)> = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        if line.is_empty() {
            continue;
        }
        validate_path(line)
            .map_err(|error| format!("manifest {} line {line_number}: {error}", path.display()))?;
        let key = line.to_lowercase();
        if let Some((first, first_line)) = seen.get(&key) {
            return Err(format!(
                "manifest {} line {line_number}: duplicate path {line:?} (first at line {first_line} as {first:?})",
                path.display()
            ));
        }
        seen.insert(key, (line.to_owned(), line_number));
        entries.push(line.to_owned());
    }
    Ok(entries)
}

fn decode_one(root: &Path, out_dir: &Path, relative: &str) -> Result<(), String> {
    let source = root.join(relative);
    let canonical = fs::canonicalize(&source)
        .map_err(|error| format!("cannot resolve source {}: {error}", source.display()))?;
    if !is_within(root, &canonical) {
        return Err(format!(
            "source {} escapes the data root via a symlink",
            source.display()
        ));
    }
    let metadata = fs::metadata(&canonical)
        .map_err(|error| format!("cannot stat source {}: {error}", source.display()))?;
    if !metadata.is_file() {
        return Err(format!("source {} is not a regular file", source.display()));
    }
    let bytes = fs::read(&canonical)
        .map_err(|error| format!("cannot read source {}: {error}", source.display()))?;
    let (width, height, decoded) = decode_image(&source, &bytes)?;
    let rgba = decoded.to_rgba8().into_raw();
    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| {
            format!(
                "source {} RGBA byte length overflows usize",
                source.display()
            )
        })?;
    if rgba.len() != expected_len {
        return Err(format!(
            "source {} decoded to {} RGBA bytes, expected {expected_len}",
            source.display(),
            rgba.len()
        ));
    }
    if HEADER_LEN.checked_add(expected_len).is_none() {
        return Err(format!(
            "source {} output byte length overflows usize",
            source.display()
        ));
    }

    let output = out_dir.join(format!("{relative}.rgba"));
    let parent = output
        .parent()
        .ok_or_else(|| format!("output {} has no parent directory", output.display()))?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "cannot create output directory {}: {error}",
            parent.display()
        )
    })?;
    write_output(&output, width, height, &rgba)
}

/// The same dimension and allocation budget the runtime decoder enforces.
fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

/// Decodes one image under the runtime's [`image::Limits`].
///
/// The header dimensions are probed first so an oversized source is rejected before a
/// pixel buffer is allocated; the decoder applies the same limits again when decoding.
fn decode_image(source: &Path, bytes: &[u8]) -> Result<(u32, u32, image::DynamicImage), String> {
    let read_dimensions = |bytes: &[u8]| -> Result<(u32, u32), image::ImageError> {
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
        reader.limits(decode_limits());
        reader.into_dimensions()
    };
    let (width, height) = read_dimensions(bytes).map_err(|error| match error {
        image::ImageError::Limits(_) => format!(
            "source {} decoded dimensions exceeding the runtime limit of {MAX_DIMENSION}x{MAX_DIMENSION}: {error}",
            source.display()
        ),
        other => format!("cannot decode source {}: {other}", source.display()),
    })?;
    if width == 0 || height == 0 {
        return Err(format!(
            "source {} decoded to zero dimensions ({width}x{height})",
            source.display()
        ));
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!(
            "source {} decoded to {width}x{height}, exceeding the runtime limit of {MAX_DIMENSION}x{MAX_DIMENSION}",
            source.display()
        ));
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_DECODE_PIXELS {
        return Err(format!(
            "source {} decoded to {width}x{height}, exceeding the runtime pixel budget of {MAX_DECODE_PIXELS}",
            source.display()
        ));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| format!("cannot decode source {}: {error}", source.display()))?;
    reader.limits(decode_limits());
    let decoded = reader
        .decode()
        .map_err(|error| format!("cannot decode source {}: {error}", source.display()))?;
    Ok((width, height, decoded))
}

fn write_output(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let file = File::create(path)
        .map_err(|error| format!("cannot create output {}: {error}", path.display()))?;
    let mut writer = BufWriter::new(file);
    let mut header = [0_u8; HEADER_LEN];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    header[8..12].copy_from_slice(&width.to_le_bytes());
    header[12..16].copy_from_slice(&height.to_le_bytes());
    writer
        .write_all(&header)
        .map_err(|error| format!("cannot write output header {}: {error}", path.display()))?;
    writer
        .write_all(rgba)
        .map_err(|error| format!("cannot write output {}: {error}", path.display()))?;
    writer
        .flush()
        .map_err(|error| format!("cannot flush output {}: {error}", path.display()))
}

fn is_within(root: &Path, candidate: &Path) -> bool {
    #[cfg(windows)]
    {
        let root = root.to_string_lossy().replace('\\', "/").to_lowercase();
        let candidate = candidate
            .to_string_lossy()
            .replace('\\', "/")
            .to_lowercase();
        candidate == root || candidate.starts_with(&format!("{root}/"))
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(root)
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_one, parallelism_with};
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn worker_count_is_bounded_by_entries_and_cpu_count() {
        assert_eq!(parallelism_with(0, 16), 0);
        assert_eq!(parallelism_with(1, 16), 1);
        assert_eq!(parallelism_with(100, 4), 4);
        assert_eq!(parallelism_with(100, 0), 1);
        assert_eq!(parallelism_with(100, 64), 8);
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
                crc = (crc >> 1) ^ mask;
            }
        }
        !crc
    }

    /// A PNG signature and IHDR declaring `width` x `height` RGBA8, plus IEND.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::from(*b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&crc32(b"IEND").to_be_bytes());
        png
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        dir.pop();
        dir.pop();
        dir.push("target");
        dir.push("test-scratch");
        dir.push(format!("media-raw-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn an_image_above_the_runtime_limits_is_rejected() {
        let root = scratch_dir("limits");
        let images = root.join("images");
        fs::create_dir_all(&images).expect("images dir");
        fs::write(images.join("wide.png"), png_header(20_000, 20_000)).expect("write wide");
        fs::write(images.join("dense.png"), png_header(8_000, 8_000)).expect("write dense");
        let root = fs::canonicalize(&root).expect("canonical root");
        let out = root.join("out");

        for relative in ["images/wide.png", "images/dense.png"] {
            let error = decode_one(&root, &out, relative).expect_err("oversized image rejected");
            assert!(
                error.contains("cannot decode source") || error.contains("exceeding the runtime"),
                "{relative}: unexpected error: {error}"
            );
            assert!(
                !out.join(format!("{relative}.rgba")).exists(),
                "{relative}: an oversized image must not write an output file"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }
}
