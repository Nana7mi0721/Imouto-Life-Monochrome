//! Packaging-time display-text cleanup.
//!
//! This command operates on an explicit staging data root. It never locates or
//! edits `work/Data` by default. Command strings are repaired through exact
//! byte spans, then the whole container is reparsed and compared so an offset
//! or length mistake cannot silently corrupt the script stream.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use wolf_format::bytes::repair_wolf_str;
use wolf_format::command::SlotStats;
use wolf_format::commonevent::CommonEventData;
use wolf_format::database::{ColumnRef, Database, FieldKind};
use wolf_format::display_text::{
    scan_common_event_strings, scan_map_strings, CommandTextSpan, TextContainer,
};
use wolf_format::mps::Map;

type CleanResult<T> = std::result::Result<T, String>;

const COMMON_EVENT: &str = "BasicData/CommonEvent.dat";
const DATABASE: &str = "BasicData/DataBase.dat";

pub fn run(args: &[OsString]) -> ExitCode {
    match run_inner(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("clean-data: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_inner(args: &[OsString]) -> CleanResult<()> {
    let options = Options::parse(args)?;
    if options.help {
        print_help();
        return Ok(());
    }
    let input = options
        .input
        .as_deref()
        .ok_or("missing --in <DIR> (staging data root)")?;
    let input = absolute_path(input)?;
    validate_data_root(&input, &options.blob_suffix)?;

    let rules = match options.map.as_deref() {
        Some(path) => parse_rule_file(path)?,
        None => Vec::new(),
    };
    let by_file = group_rules(&rules)?;

    let mut report = CleanReport::new(&input, options.dry_run);
    report.rules_loaded = rules.len();

    let mut files: BTreeSet<String> = BTreeSet::from([COMMON_EVENT.to_owned()]);
    files.extend(map_paths(&input, &options.blob_suffix)?);
    files.extend(by_file.keys().cloned());
    for file in files {
        let rule_indices = by_file.get(&file).map(Vec::as_slice).unwrap_or(&[]);
        if file == DATABASE {
            clean_database(
                &input,
                &file,
                &rules,
                rule_indices,
                options.dry_run,
                &mut report,
                &options.blob_suffix,
            )?;
        } else {
            clean_command_file(
                &input,
                &file,
                &rules,
                rule_indices,
                options.dry_run,
                &mut report,
                &options.blob_suffix,
            )?;
        }
    }

    report.print_summary();

    if let Some(path) = options.report {
        let path = absolute_path(&path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        fs::write(&path, report.to_markdown())
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        println!("clean-data report: {}", path.display());
    }
    Ok(())
}

#[derive(Default)]
struct Options {
    input: Option<PathBuf>,
    map: Option<PathBuf>,
    report: Option<PathBuf>,
    blob_suffix: String,
    dry_run: bool,
    help: bool,
}

impl Options {
    fn parse(args: &[OsString]) -> CleanResult<Self> {
        let mut options = Self::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let token = arg
                .to_str()
                .ok_or_else(|| format!("option is not valid Unicode: {}", arg.to_string_lossy()))?;
            match token {
                "--in" | "--input" => {
                    options.input = Some(PathBuf::from(
                        iter.next().ok_or("option --in requires a value")?,
                    ));
                }
                "--map" => {
                    options.map = Some(PathBuf::from(
                        iter.next().ok_or("option --map requires a value")?,
                    ));
                }
                "--report" => {
                    options.report = Some(PathBuf::from(
                        iter.next().ok_or("option --report requires a value")?,
                    ));
                }
                "--blob-suffix" => {
                    let value = iter.next().ok_or("option --blob-suffix requires a value")?;
                    options.blob_suffix = value
                        .to_str()
                        .ok_or("option --blob-suffix must be valid Unicode")?
                        .to_owned();
                }
                "--dry-run" => options.dry_run = true,
                "--help" | "-h" => options.help = true,
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(options)
    }
}

fn print_help() {
    println!("wolf-cli clean-data — repair display strings in a staging Data tree");
    println!();
    println!("USAGE:");
    println!(
        "    wolf-cli clean-data --in <DIR> [--map <FILE>] [--blob-suffix S] [--dry-run] [--report <FILE>]"
    );
    println!();
    println!("OPTIONS:");
    println!("    --in <DIR>       Staging data root containing BasicData/ and MapData/.");
    println!("    --map <FILE>     Explicit replacement rules (TOML subset).");
    println!("    --dry-run        Scan and validate without changing any data file.");
    println!("    --report <FILE>  Write a Markdown audit report.");
    println!("    --blob-suffix S  Physical data files end in S (Android uses .blob).");
}

fn validate_data_root(root: &Path, blob_suffix: &str) -> CleanResult<()> {
    validate_blob_suffix(blob_suffix)?;
    if !physical_path(root, COMMON_EVENT, blob_suffix).is_file() {
        return Err(format!(
            "{} has no BasicData/CommonEvent.dat",
            root.display()
        ));
    }
    if !root.join("MapData").is_dir() {
        return Err(format!("{} has no MapData/", root.display()));
    }
    Ok(())
}

fn validate_blob_suffix(suffix: &str) -> CleanResult<()> {
    if suffix.is_empty() {
        return Ok(());
    }
    let mut chars = suffix.chars();
    if chars.next() != Some('.') {
        return Err(format!(
            "--blob-suffix must be empty or a simple dot-prefixed extension: {suffix:?}"
        ));
    }
    let extension = &suffix[1..];
    if extension.is_empty()
        || !extension
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(format!(
            "--blob-suffix must be empty or a simple dot-prefixed extension: {suffix:?}"
        ));
    }
    Ok(())
}

fn physical_path(root: &Path, logical: &str, blob_suffix: &str) -> PathBuf {
    root.join(format!("{logical}{blob_suffix}"))
}

fn absolute_path(path: &Path) -> CleanResult<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| format!("cannot resolve {}: {error}", path.display()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RuleTarget {
    Command {
        file: String,
        event_id: u32,
        page: Option<usize>,
        pc: usize,
        string_index: usize,
    },
    Database {
        file: String,
        db_type: usize,
        row: usize,
        column: usize,
    },
}

impl RuleTarget {
    fn file(&self) -> &str {
        match self {
            Self::Command { file, .. } | Self::Database { file, .. } => file,
        }
    }
}

#[derive(Debug, Clone)]
struct Rule {
    target: RuleTarget,
    expected_sha256: [u8; 32],
    expected_text: Option<String>,
    replacement: String,
}

fn group_rules(rules: &[Rule]) -> CleanResult<BTreeMap<String, Vec<usize>>> {
    let mut grouped: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut targets = BTreeSet::new();
    for (index, rule) in rules.iter().enumerate() {
        if !targets.insert(rule.target.clone()) {
            return Err(format!("duplicate rule target: {:?}", rule.target));
        }
        grouped
            .entry(rule.target.file().to_owned())
            .or_default()
            .push(index);
    }
    Ok(grouped)
}

#[derive(Default)]
struct RuleBuilder {
    kind: Option<String>,
    file: Option<String>,
    event_id: Option<u32>,
    page: Option<usize>,
    pc: Option<usize>,
    string_index: Option<usize>,
    db_type: Option<usize>,
    row: Option<usize>,
    column: Option<usize>,
    expected_sha256: Option<[u8; 32]>,
    expected_text: Option<String>,
    replacement: Option<String>,
}

impl RuleBuilder {
    fn finish(self, line: usize) -> CleanResult<Rule> {
        let file = normalise_rule_file(
            self.file
                .ok_or_else(|| format!("rule ending near line {line} has no file"))?,
        )?;
        let expected_sha256 = self
            .expected_sha256
            .ok_or_else(|| format!("rule {file} has no expected_sha256"))?;
        let replacement = self
            .replacement
            .ok_or_else(|| format!("rule {file} has no replacement"))?;
        if replacement.contains('\0') {
            return Err(format!("rule {file} replacement contains NUL"));
        }
        if replacement.len() > 1 << 20 {
            return Err(format!("rule {file} replacement is unreasonably large"));
        }

        let kind = self.kind.as_deref().unwrap_or(if self.db_type.is_some() {
            "database"
        } else {
            "command"
        });
        let target = match kind {
            "command" => {
                if self.db_type.is_some() || self.row.is_some() || self.column.is_some() {
                    return Err(format!("command rule {file} has database fields"));
                }
                RuleTarget::Command {
                    file,
                    event_id: self.event_id.ok_or("command rule is missing event_id")?,
                    page: self.page,
                    pc: self.pc.ok_or("command rule is missing pc")?,
                    string_index: self
                        .string_index
                        .ok_or("command rule is missing str_index")?,
                }
            }
            "database" => {
                if self.event_id.is_some()
                    || self.page.is_some()
                    || self.pc.is_some()
                    || self.string_index.is_some()
                {
                    return Err(format!("database rule {file} has command fields"));
                }
                RuleTarget::Database {
                    file,
                    db_type: self.db_type.ok_or("database rule is missing db_type")?,
                    row: self.row.ok_or("database rule is missing row")?,
                    column: self.column.ok_or("database rule is missing column")?,
                }
            }
            other => return Err(format!("unknown rule kind '{other}'")),
        };
        Ok(Rule {
            target,
            expected_sha256,
            expected_text: self.expected_text,
            replacement,
        })
    }
}

fn normalise_rule_file(file: String) -> CleanResult<String> {
    let file = file.replace('\\', "/");
    let path = Path::new(&file);
    if file.starts_with('/')
        || file.starts_with("//")
        || path.is_absolute()
        || file.contains(':')
        || file.split('/').any(|part| part == ".." || part.is_empty())
    {
        return Err(format!(
            "rule file must be relative and inside Data: {file}"
        ));
    }
    Ok(file)
}

fn parse_rule_file(path: &Path) -> CleanResult<Vec<Rule>> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut rules = Vec::new();
    let mut builder: Option<RuleBuilder> = None;
    for (line_number, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[rules]]" {
            if let Some(previous) = builder.take() {
                rules.push(previous.finish(line_number)?);
            }
            builder = Some(RuleBuilder::default());
            continue;
        }
        let builder = builder.as_mut().ok_or_else(|| {
            format!(
                "{}:{}: key outside [[rules]]",
                path.display(),
                line_number + 1
            )
        })?;
        let (key, value) = line.split_once('=').ok_or_else(|| {
            format!(
                "{}:{}: expected key = value",
                path.display(),
                line_number + 1
            )
        })?;
        let key = key.trim();
        let value = value.trim();
        match key {
            "kind" => builder.kind = Some(parse_toml_string(value)?),
            "file" => builder.file = Some(parse_toml_string(value)?),
            "event_id" => builder.event_id = Some(parse_toml_u32(value)?),
            "page" => builder.page = Some(parse_toml_usize(value)?),
            "pc" => builder.pc = Some(parse_toml_usize(value)?),
            "str_index" => builder.string_index = Some(parse_toml_usize(value)?),
            "db_type" => builder.db_type = Some(parse_toml_usize(value)?),
            "row" => builder.row = Some(parse_toml_usize(value)?),
            "column" => builder.column = Some(parse_toml_usize(value)?),
            "expected_sha256" => {
                builder.expected_sha256 = Some(parse_sha256(&parse_toml_string(value)?)?);
            }
            "expected" => builder.expected_text = Some(parse_toml_string(value)?),
            "replacement" => builder.replacement = Some(parse_toml_string(value)?),
            other => {
                return Err(format!(
                    "{}:{}: unknown key '{other}'",
                    path.display(),
                    line_number + 1
                ))
            }
        }
    }
    if let Some(builder) = builder {
        rules.push(builder.finish(text.lines().count())?);
    }
    Ok(rules)
}

fn parse_toml_usize(value: &str) -> CleanResult<usize> {
    value
        .parse()
        .map_err(|error| format!("expected non-negative integer, got {value:?}: {error}"))
}

fn parse_toml_u32(value: &str) -> CleanResult<u32> {
    value
        .parse()
        .map_err(|error| format!("expected u32 integer, got {value:?}: {error}"))
}

fn parse_toml_string(value: &str) -> CleanResult<String> {
    let mut chars = value.chars();
    if chars.next() != Some('"') {
        return Err(format!("expected a double-quoted string, got {value:?}"));
    }
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err(format!("trailing characters after string: {value:?}"));
                }
                return Ok(out);
            }
            '\\' => {
                let escaped = chars
                    .next()
                    .ok_or_else(|| "unterminated string escape".to_owned())?;
                match escaped {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => out.push(parse_unicode_escape(&mut chars, 4)?),
                    'U' => out.push(parse_unicode_escape(&mut chars, 8)?),
                    other => return Err(format!("unsupported string escape \\{other}")),
                }
            }
            other => out.push(other),
        }
    }
    Err("unterminated string".to_owned())
}

fn parse_unicode_escape(
    chars: &mut impl Iterator<Item = char>,
    digits: usize,
) -> CleanResult<char> {
    let mut value = 0u32;
    for _ in 0..digits {
        let digit = chars
            .next()
            .and_then(|ch| ch.to_digit(16))
            .ok_or_else(|| "invalid unicode escape".to_owned())?;
        value = value * 16 + digit;
    }
    char::from_u32(value).ok_or_else(|| format!("invalid Unicode scalar U+{value:04X}"))
}

fn parse_sha256(value: &str) -> CleanResult<[u8; 32]> {
    if value.len() != 64 {
        return Err(format!(
            "SHA-256 must be 64 hex digits, got {}",
            value.len()
        ));
    }
    let mut out = [0u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let hi = hex_digit(pair[0])?;
        let lo = hex_digit(pair[1])?;
        out[index] = hi * 16 + lo;
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> CleanResult<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        other => Err(format!("invalid hex digit '{}'", other as char)),
    }
}

fn clean_command_file(
    root: &Path,
    file: &str,
    rules: &[Rule],
    rule_indices: &[usize],
    dry_run: bool,
    report: &mut CleanReport,
    blob_suffix: &str,
) -> CleanResult<()> {
    let path = physical_path(root, file, blob_suffix);
    let data =
        fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let container = command_container(file)?;
    let spans = scan_command_file(&data, container, file)?;
    let mut replacements = BTreeMap::<usize, Replacement>::new();
    let mut explicit = BTreeSet::new();

    for &rule_index in rule_indices {
        let rule = &rules[rule_index];
        let matched: Vec<&CommandTextSpan> = spans
            .iter()
            .filter(|span| rule_matches_span(rule, span))
            .collect();
        if matched.len() != 1 {
            return Err(format!(
                "rule {} matched {} spans in {file}",
                describe_rule(&rule.target),
                matched.len()
            ));
        }
        let span = matched[0];
        if !span.display {
            return Err(format!(
                "rule {} targets a non-display string (opcode {})",
                describe_rule(&rule.target),
                span.opcode
            ));
        }
        let raw = span_payload(&data, span)?;
        let actual = sha256(raw);
        if actual != rule.expected_sha256 {
            if span.text == rule.replacement && actual == sha256(rule.replacement.as_bytes()) {
                report.already_clean += 1;
                continue;
            }
            return Err(format!(
                "rule {} hash mismatch: expected {}, got {}",
                describe_rule(&rule.target),
                hex(&rule.expected_sha256),
                hex(&actual)
            ));
        }
        if let Some(expected) = &rule.expected_text {
            if &span.text != expected {
                return Err(format!(
                    "rule {} expected text {:?}, got {:?}",
                    describe_rule(&rule.target),
                    expected,
                    span.text
                ));
            }
        }
        if !explicit.insert(span.len_offset) {
            return Err(format!(
                "multiple rules target {} in {file}",
                describe_rule(&rule.target)
            ));
        }
        replacements.insert(
            span.len_offset,
            Replacement {
                start: span.len_offset,
                total_len: span.total_len,
                text: rule.replacement.clone(),
                kind: RepairKind::Mapped,
                location: span_location(span),
                old: span.text.clone(),
            },
        );
    }

    for span in &spans {
        if !span.display || replacements.contains_key(&span.len_offset) {
            continue;
        }
        let raw = span_payload(&data, span)?;
        if let Some((text, kind)) = repair_wolf_str(raw) {
            replacements.insert(
                span.len_offset,
                Replacement {
                    start: span.len_offset,
                    total_len: span.total_len,
                    text,
                    kind: match kind {
                        wolf_format::bytes::WolfTextRepair::OddA1Run => RepairKind::AutoOddA1,
                        wolf_format::bytes::WolfTextRepair::TrailingGbkLead => {
                            RepairKind::AutoTrailingLead
                        }
                    },
                    location: span_location(span),
                    old: span.text.clone(),
                },
            );
        }
    }

    for span in &spans {
        if span.display
            && !replacements.contains_key(&span.len_offset)
            && has_fullwidth_kana(&span.text)
        {
            report.japanese_candidates.push(JapaneseCandidate {
                file: file.to_owned(),
                location: span_location(span),
                text: span.text.clone(),
            });
        }
    }

    let replacements: Vec<Replacement> = replacements.into_values().collect();
    report.op250_strings_checked += spans.iter().filter(|span| span.opcode == 250).count();
    if replacements.is_empty() {
        report.scanned_files.push(file.to_owned());
        report.command_strings_scanned += spans.len();
        return Ok(());
    }

    let output = splice_t_strs(&data, &replacements)?;
    verify_command_rewrite(&data, &output, container, &replacements)?;
    if !dry_run {
        write_atomic(&path, &output)?;
    }
    report.scanned_files.push(file.to_owned());
    report.command_strings_scanned += spans.len();
    for replacement in replacements {
        report.command_repairs.push(CommandRepairReport {
            file: file.to_owned(),
            location: replacement.location,
            kind: replacement.kind,
            old: replacement.old,
            new: replacement.text,
        });
    }
    Ok(())
}

fn has_fullwidth_kana(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{3040}'..='\u{30FF}').contains(&ch))
}

fn command_container(file: &str) -> CleanResult<TextContainer> {
    if file == COMMON_EVENT {
        Ok(TextContainer::CommonEvent)
    } else if file.starts_with("MapData/") && file.to_ascii_lowercase().ends_with(".mps") {
        Ok(TextContainer::Map)
    } else {
        Err(format!("unsupported command file: {file}"))
    }
}

fn scan_command_file(
    data: &[u8],
    container: TextContainer,
    file: &str,
) -> CleanResult<Vec<CommandTextSpan>> {
    match container {
        TextContainer::CommonEvent => {
            scan_common_event_strings(data).map_err(|error| format!("{file}: {error}"))
        }
        TextContainer::Map => scan_map_strings(data).map_err(|error| format!("{file}: {error}")),
    }
}

fn map_paths(root: &Path, blob_suffix: &str) -> CleanResult<Vec<String>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root.join("MapData"))
        .map_err(|error| format!("cannot list {}/MapData: {error}", root.display()))?
    {
        let entry = entry.map_err(|error| format!("cannot list MapData entry: {error}"))?;
        let path = entry.path();
        if path.is_file() {
            let name = path
                .file_name()
                .ok_or("MapData entry has no file name")?
                .to_string_lossy();
            // With a blob suffix only the physical suffixed names exist. Falling back
            // to the unsuffixed name here would later append the suffix a second time
            // and read a file that is not on disk.
            let Some(logical) = name.strip_suffix(blob_suffix) else {
                continue;
            };
            if logical
                .rsplit_once('.')
                .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("mps"))
            {
                out.push(format!("MapData/{logical}"));
            }
        }
    }
    out.sort();
    Ok(out)
}

fn rule_matches_span(rule: &Rule, span: &CommandTextSpan) -> bool {
    let RuleTarget::Command {
        event_id,
        page,
        pc,
        string_index,
        ..
    } = &rule.target
    else {
        return false;
    };
    span.event_id == *event_id
        && span.page == *page
        && span.pc == *pc
        && span.string_index == *string_index
}

fn span_payload<'a>(data: &'a [u8], span: &CommandTextSpan) -> CleanResult<&'a [u8]> {
    let end = span
        .len_offset
        .checked_add(4)
        .ok_or("span offset overflow")?;
    let length_bytes = data
        .get(span.len_offset..end)
        .ok_or("span length word is out of bounds")?;
    let length = u32::from_le_bytes([
        length_bytes[0],
        length_bytes[1],
        length_bytes[2],
        length_bytes[3],
    ]) as usize;
    let payload_end = end.checked_add(length).ok_or("span payload overflow")?;
    let payload = data
        .get(end..payload_end)
        .ok_or("span payload is out of bounds")?;
    let end = payload
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(payload.len());
    Ok(&payload[..end])
}

fn span_location(span: &CommandTextSpan) -> String {
    match span.page {
        Some(page) => format!(
            "event {} page {} pc {} s[{}] op {}",
            span.event_id, page, span.pc, span.string_index, span.opcode
        ),
        None => format!(
            "event {} pc {} s[{}] op {}",
            span.event_id, span.pc, span.string_index, span.opcode
        ),
    }
}

fn describe_rule(target: &RuleTarget) -> String {
    match target {
        RuleTarget::Command {
            file,
            event_id,
            page,
            pc,
            string_index,
        } => format!("{file}: event {event_id} page {page:?} pc {pc} s[{string_index}]"),
        RuleTarget::Database {
            file,
            db_type,
            row,
            column,
        } => format!("{file}: type {db_type} row {row} column {column}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepairKind {
    Mapped,
    AutoOddA1,
    AutoTrailingLead,
}

impl RepairKind {
    fn label(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::AutoOddA1 => "auto odd-A1",
            Self::AutoTrailingLead => "auto trailing-lead",
        }
    }
}

struct Replacement {
    start: usize,
    total_len: usize,
    text: String,
    kind: RepairKind,
    location: String,
    old: String,
}

fn splice_t_strs(data: &[u8], replacements: &[Replacement]) -> CleanResult<Vec<u8>> {
    let mut replacements = replacements.to_vec();
    replacements.sort_by_key(|replacement| replacement.start);
    let mut out = Vec::with_capacity(data.len());
    let mut cursor = 0usize;
    for replacement in replacements {
        let end = replacement
            .start
            .checked_add(replacement.total_len)
            .ok_or("replacement range overflow")?;
        if replacement.start < cursor || end > data.len() {
            return Err("replacement ranges overlap or exceed the file".to_owned());
        }
        out.extend_from_slice(&data[cursor..replacement.start]);
        let text = replacement.text.as_bytes();
        let length = u32::try_from(text.len() + 1)
            .map_err(|_| "replacement UTF-8 is too long for t_str".to_owned())?;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(text);
        out.push(0);
        cursor = end;
    }
    out.extend_from_slice(&data[cursor..]);
    Ok(out)
}

impl Clone for Replacement {
    fn clone(&self) -> Self {
        Self {
            start: self.start,
            total_len: self.total_len,
            text: self.text.clone(),
            kind: self.kind,
            location: self.location.clone(),
            old: self.old.clone(),
        }
    }
}

fn verify_command_rewrite(
    before: &[u8],
    after: &[u8],
    container: TextContainer,
    replacements: &[Replacement],
) -> CleanResult<()> {
    let before_spans = scan_command_file(before, container, "before rewrite")?;
    let after_spans = scan_command_file(after, container, "after rewrite")?;
    if before_spans.len() != after_spans.len() {
        return Err(format!(
            "rewrite changed command-string count: {} -> {}",
            before_spans.len(),
            after_spans.len()
        ));
    }
    let targets: BTreeMap<usize, &Replacement> = replacements
        .iter()
        .map(|replacement| (replacement.start, replacement))
        .collect();
    for (old_span, new_span) in before_spans.iter().zip(&after_spans) {
        if (
            old_span.container,
            old_span.event_id,
            old_span.page,
            old_span.pc,
            old_span.string_index,
            old_span.opcode,
        ) != (
            new_span.container,
            new_span.event_id,
            new_span.page,
            new_span.pc,
            new_span.string_index,
            new_span.opcode,
        ) {
            return Err("rewrite changed command-string ownership".to_owned());
        }
        if let Some(replacement) = targets.get(&old_span.len_offset) {
            if new_span.text != replacement.text {
                return Err(format!(
                    "rewrite verification failed at {}",
                    replacement.location
                ));
            }
        } else if old_span.text != new_span.text {
            return Err(format!(
                "rewrite changed non-target string at {}",
                span_location(old_span)
            ));
        }
    }

    let before_op250: Vec<&str> = before_spans
        .iter()
        .filter(|span| span.opcode == 250)
        .map(|span| span.text.as_str())
        .collect();
    let after_op250: Vec<&str> = after_spans
        .iter()
        .filter(|span| span.opcode == 250)
        .map(|span| span.text.as_str())
        .collect();
    if before_op250 != after_op250 {
        return Err("rewrite changed an op250 label".to_owned());
    }
    if after_spans
        .iter()
        .any(|span| span.display && span.text.contains('\u{FFFD}'))
    {
        return Err("rewrite left U+FFFD in display text".to_owned());
    }

    match container {
        TextContainer::CommonEvent => {
            let before = CommonEventData::parse(before)
                .map_err(|error| format!("before rewrite CommonEvent parse: {error}"))?;
            let after = CommonEventData::parse(after)
                .map_err(|error| format!("after rewrite CommonEvent parse: {error}"))?;
            if before.events.len() != after.events.len() {
                return Err("rewrite changed common-event count".to_owned());
            }
            compare_stats("common events", &before.stats(), &after.stats())?;
        }
        TextContainer::Map => {
            let before =
                Map::parse(before).map_err(|error| format!("before rewrite map parse: {error}"))?;
            let after =
                Map::parse(after).map_err(|error| format!("after rewrite map parse: {error}"))?;
            if before.events.len() != after.events.len() {
                return Err("rewrite changed map-event count".to_owned());
            }
            compare_stats("map", &before.stats(), &after.stats())?;
        }
    }
    Ok(())
}

fn compare_stats(what: &str, before: &SlotStats, after: &SlotStats) -> CleanResult<()> {
    if before.slots != after.slots
        || before.param_count_zero != after.param_count_zero
        || before.opcodes != after.opcodes
        || before.max_branch_depth != after.max_branch_depth
        || before.move_route_tails != after.move_route_tails
        || before.param_layout_mismatches != after.param_layout_mismatches
    {
        return Err(format!("rewrite changed {what} instruction statistics"));
    }
    Ok(())
}

fn clean_database(
    root: &Path,
    file: &str,
    rules: &[Rule],
    rule_indices: &[usize],
    dry_run: bool,
    report: &mut CleanReport,
    blob_suffix: &str,
) -> CleanResult<()> {
    let path = physical_path(root, file, blob_suffix);
    let before =
        fs::read(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut database = Database::parse(&before).map_err(|error| format!("{file}: {error}"))?;
    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();

    for &rule_index in rule_indices {
        let rule = &rules[rule_index];
        let RuleTarget::Database {
            db_type,
            row,
            column,
            ..
        } = &rule.target
        else {
            return Err(format!("{file} has a non-database rule"));
        };
        if !seen.insert((*db_type, *row, *column)) {
            return Err(format!(
                "multiple rules target {file} type {db_type} row {row} column {column}"
            ));
        }
        let table = database
            .types
            .get(*db_type)
            .ok_or_else(|| format!("{file} has no database type {db_type}"))?;
        let field = table
            .fields
            .get(*column)
            .ok_or_else(|| format!("{file} type {db_type} has no column {column}"))?;
        let FieldKind::Str(string_slot) = field else {
            return Err(format!(
                "{file} type {db_type} column {column} is not a text column"
            ));
        };
        let row_data = table
            .rows
            .get(*row)
            .ok_or_else(|| format!("{file} type {db_type} has no row {row}"))?;
        let old = row_data
            .strings
            .get(*string_slot)
            .ok_or_else(|| format!("{file} type {db_type} row {row} has no text cell"))?
            .clone();
        let actual = sha256(old.as_bytes());
        if actual != rule.expected_sha256 {
            if old == rule.replacement {
                report.already_clean += 1;
                continue;
            }
            return Err(format!(
                "rule {} hash mismatch: expected {}, got {}",
                describe_rule(&rule.target),
                hex(&rule.expected_sha256),
                hex(&actual)
            ));
        }
        if let Some(expected) = &rule.expected_text {
            if &old != expected {
                return Err(format!(
                    "rule {} expected {:?}, got {:?}",
                    describe_rule(&rule.target),
                    expected,
                    old
                ));
            }
        }
        database
            .set_text(*db_type, *row, ColumnRef::Index(*column), &rule.replacement)
            .map_err(|error| format!("cannot patch {}: {error}", describe_rule(&rule.target)))?;
        targets.push((*db_type, *row, *column));
        report.database_repairs.push(DatabaseRepairReport {
            file: file.to_owned(),
            location: format!("type {db_type} row {row} column {column}"),
            old,
            new: rule.replacement.clone(),
        });
    }

    if targets.is_empty() {
        report.scanned_files.push(file.to_owned());
        return Ok(());
    }
    let after = database
        .try_to_bytes()
        .map_err(|error| format!("cannot serialize {file}: {error}"))?;
    verify_database_rewrite(&before, &after, &targets)?;
    if !dry_run {
        write_atomic(&path, &after)?;
    }
    report.scanned_files.push(file.to_owned());
    Ok(())
}

fn verify_database_rewrite(
    before: &[u8],
    after: &[u8],
    targets: &[(usize, usize, usize)],
) -> CleanResult<()> {
    let before =
        Database::parse(before).map_err(|error| format!("before database parse: {error}"))?;
    let after = Database::parse(after).map_err(|error| format!("after database parse: {error}"))?;
    if before.types.len() != after.types.len() {
        return Err("database rewrite changed type count".to_owned());
    }
    for (type_index, (old_type, new_type)) in before.types.iter().zip(&after.types).enumerate() {
        if old_type.data_id_method != new_type.data_id_method
            || old_type.fields != new_type.fields
            || old_type.rows.len() != new_type.rows.len()
        {
            return Err(format!(
                "database rewrite changed type {type_index} metadata"
            ));
        }
        for (row_index, (old_row, new_row)) in old_type.rows.iter().zip(&new_type.rows).enumerate()
        {
            if old_row.numbers != new_row.numbers {
                return Err(format!(
                    "database rewrite changed numeric data at type {type_index} row {row_index}"
                ));
            }
            for (column, field) in old_type.fields.iter().enumerate() {
                let FieldKind::Str(slot) = field else {
                    continue;
                };
                let old_text = old_row.strings.get(*slot);
                let new_text = new_row.strings.get(*slot);
                if old_text != new_text && !targets.contains(&(type_index, row_index, column)) {
                    return Err(format!(
                        "database rewrite changed non-target text at type {type_index} row {row_index} column {column}"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> CleanResult<()> {
    static TEMP_SERIAL: AtomicU64 = AtomicU64::new(0);

    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| format!("cannot write {}: path has no file name", path.display()))?
        .to_string_lossy();
    for _ in 0..32 {
        let serial = TEMP_SERIAL.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".{name}.clean-data-{}-{serial}.tmp",
            std::process::id()
        ));
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("cannot write {}: {error}", temp.display()));
            }
        };
        if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(format!("cannot write {}: {error}", temp.display()));
        }
        drop(file);
        if let Err(error) = fs::rename(&temp, path) {
            let _ = fs::remove_file(&temp);
            return Err(format!("cannot replace {}: {error}", path.display()));
        }
        return Ok(());
    }
    Err(format!(
        "cannot write {}: exhausted unique temporary names",
        path.display()
    ))
}

struct CleanReport {
    input: PathBuf,
    dry_run: bool,
    rules_loaded: usize,
    command_strings_scanned: usize,
    scanned_files: Vec<String>,
    command_repairs: Vec<CommandRepairReport>,
    database_repairs: Vec<DatabaseRepairReport>,
    japanese_candidates: Vec<JapaneseCandidate>,
    op250_strings_checked: usize,
    already_clean: usize,
}

struct CommandRepairReport {
    file: String,
    location: String,
    kind: RepairKind,
    old: String,
    new: String,
}

struct DatabaseRepairReport {
    file: String,
    location: String,
    old: String,
    new: String,
}

struct JapaneseCandidate {
    file: String,
    location: String,
    text: String,
}

impl CleanReport {
    fn new(input: &Path, dry_run: bool) -> Self {
        Self {
            input: input.to_path_buf(),
            dry_run,
            rules_loaded: 0,
            command_strings_scanned: 0,
            scanned_files: Vec::new(),
            command_repairs: Vec::new(),
            database_repairs: Vec::new(),
            japanese_candidates: Vec::new(),
            op250_strings_checked: 0,
            already_clean: 0,
        }
    }

    fn print_summary(&self) {
        let auto = self
            .command_repairs
            .iter()
            .filter(|repair| repair.kind != RepairKind::Mapped)
            .count();
        let mapped = self.command_repairs.len() - auto;
        println!("clean-data {}", if self.dry_run { "(dry run)" } else { "" });
        println!("  data root       : {}", self.input.display());
        println!("  rules           : {}", self.rules_loaded);
        println!("  command strings : {}", self.command_strings_scanned);
        println!("  mapped repairs  : {mapped}");
        println!("  auto repairs    : {auto}");
        println!("  database repairs: {}", self.database_repairs.len());
        println!(
            "  op250 labels    : {} (unchanged)",
            self.op250_strings_checked
        );
        println!("  already clean   : {}", self.already_clean);
        if !self.japanese_candidates.is_empty() {
            println!(
                "  Japanese candidates: {} (not changed automatically)",
                self.japanese_candidates.len()
            );
        }
    }

    fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Display-text cleanup audit\n\n");
        out.push_str(&format!("- Data root: `{}`\n", self.input.display()));
        out.push_str(&format!("- Dry run: `{}`\n", self.dry_run));
        out.push_str(&format!("- Rules loaded: {}\n", self.rules_loaded));
        out.push_str(&format!(
            "- Command strings scanned: {}\n",
            self.command_strings_scanned
        ));
        out.push_str(&format!(
            "- Command repairs: {}\n",
            self.command_repairs.len()
        ));
        out.push_str(&format!(
            "- Database repairs: {}\n\n",
            self.database_repairs.len()
        ));
        out.push_str(&format!(
            "- op250 labels checked unchanged: {}\n\n",
            self.op250_strings_checked
        ));
        out.push_str(&format!(
            "- Already-clean rule hits: {}\n\n",
            self.already_clean
        ));

        out.push_str("| File | Location | Kind | Before | After |\n");
        out.push_str("|---|---|---|---|---|\n");
        for repair in &self.command_repairs {
            out.push_str(&format!(
                "| `{}` | {} | {} | `{:?}` | `{:?}` |\n",
                repair.file,
                repair.location,
                repair.kind.label(),
                repair.old,
                repair.new
            ));
        }
        for repair in &self.database_repairs {
            out.push_str(&format!(
                "| `{}` | {} | mapped database | `{:?}` | `{:?}` |\n",
                repair.file, repair.location, repair.old, repair.new
            ));
        }
        if !self.japanese_candidates.is_empty() {
            out.push_str("\n## Japanese display-text candidates\n\n");
            out.push_str(
                "These are reported for human review and were not changed automatically.\n\n",
            );
            for candidate in &self.japanese_candidates {
                out.push_str(&format!(
                    "- `{}` {}: `{:?}`\n",
                    candidate.file, candidate.location, candidate.text
                ));
            }
        }
        out
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let mut work = state;
        for index in 0..64 {
            let s1 = work[4].rotate_right(6) ^ work[4].rotate_right(11) ^ work[4].rotate_right(25);
            let ch = (work[4] & work[5]) ^ (!work[4] & work[6]);
            let temp1 = work[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(words[index]);
            let s0 = work[0].rotate_right(2) ^ work[0].rotate_right(13) ^ work[0].rotate_right(22);
            let maj = (work[0] & work[1]) ^ (work[0] & work[2]) ^ (work[1] & work[2]);
            let temp2 = s0.wrapping_add(maj);
            work[7] = work[6];
            work[6] = work[5];
            work[5] = work[4];
            work[4] = work[3].wrapping_add(temp1);
            work[3] = work[2];
            work[2] = work[1];
            work[1] = work[0];
            work[0] = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip(work) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_exact_mut(4).zip(state) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH_SERIAL: AtomicU64 = AtomicU64::new(0);

    struct ScratchDir {
        path: PathBuf,
    }

    impl ScratchDir {
        fn new(label: &str) -> Self {
            let serial = SCRATCH_SERIAL.fetch_add(1, Ordering::Relaxed);
            let path = repo_root()
                .join("target/test-scratch/clean_data_e2e")
                .join(format!("{label}-{}-{serial}", std::process::id()));
            if path.exists() {
                fs::remove_dir_all(&path).expect("remove stale clean_data scratch");
            }
            fs::create_dir_all(&path).expect("create clean_data scratch");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!(
                        "clean_data test scratch cleanup failed at {}: {error}",
                        self.path.display()
                    );
                }
            }
        }
    }

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/wolf-cli must live two levels below the repository root")
            .to_path_buf()
    }

    fn data_root() -> PathBuf {
        match std::env::var_os("WOLF_DATA_ROOT") {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(value);
                if path.is_absolute() {
                    path
                } else {
                    repo_root().join(path)
                }
            }
            _ => repo_root().join("work/Data"),
        }
    }

    fn stage_data(scratch: &ScratchDir, blob_suffix: &str) -> Option<PathBuf> {
        let root = scratch.path().join("Data");
        fs::create_dir_all(root.join("BasicData")).expect("create staged BasicData");
        fs::create_dir_all(root.join("MapData")).expect("create staged MapData");
        for logical in [COMMON_EVENT, DATABASE] {
            let source = data_root().join(logical);
            let bytes = match fs::read(&source) {
                Ok(bytes) => bytes,
                Err(error) => {
                    eprintln!(
                        "skipping clean_data e2e: cannot read {}: {error}",
                        source.display()
                    );
                    return None;
                }
            };
            let destination = root.join(format!("{logical}{blob_suffix}"));
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).expect("create staged file parent");
            }
            fs::write(&destination, bytes).expect("write staged data file");
        }
        Some(root)
    }

    fn clean_data_temp_files(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .expect("list scratch directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains(".clean-data-"))
            })
            .collect()
    }

    fn common_event_spans(data: &[u8]) -> Vec<CommandTextSpan> {
        scan_command_file(data, TextContainer::CommonEvent, COMMON_EVENT)
            .expect("scan staged CommonEvent.dat")
    }

    fn clean_choice_span(spans: &[CommandTextSpan]) -> &CommandTextSpan {
        spans
            .iter()
            .find(|span| {
                span.event_id == 250
                    && span.page.is_none()
                    && span.pc == 287
                    && span.opcode == 102
                    && span.string_index == 0
                    && span.display
                    && !span.text.is_empty()
            })
            .expect("CE250 pc=287 op102 s[0] must be a display string")
    }

    fn text_payload<'a>(data: &'a [u8], span: &CommandTextSpan) -> &'a [u8] {
        span_payload(data, span).expect("read command string payload")
    }

    fn command_rule(span: &CommandTextSpan, expected_sha256: [u8; 32], replacement: &str) -> Rule {
        Rule {
            target: RuleTarget::Command {
                file: COMMON_EVENT.to_owned(),
                event_id: span.event_id,
                page: span.page,
                pc: span.pc,
                string_index: span.string_index,
            },
            expected_sha256,
            expected_text: None,
            replacement: replacement.to_owned(),
        }
    }

    fn rewritten_span_text(data: &[u8], target: &CommandTextSpan) -> String {
        common_event_spans(data)
            .into_iter()
            .find(|span| {
                span.event_id == target.event_id
                    && span.page == target.page
                    && span.pc == target.pc
                    && span.opcode == target.opcode
                    && span.string_index == target.string_index
            })
            .expect("target span after rewrite")
            .text
    }

    fn command_rule_toml(
        span: &CommandTextSpan,
        expected_sha256: &[u8; 32],
        replacement: &str,
    ) -> String {
        assert!(span.page.is_none(), "common-event rules need no page field");
        format!(
            "[[rules]]\nkind = \"command\"\nfile = \"{COMMON_EVENT}\"\nevent_id = {}\npc = {}\nstr_index = {}\nexpected_sha256 = \"{}\"\nreplacement = \"{replacement}\"\n",
            span.event_id,
            span.pc,
            span.string_index,
            hex(expected_sha256),
        )
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn parses_rule_strings_with_wolf_escapes() {
        assert_eq!(
            parse_toml_string(r#""\\E一起看了。\n是个粪作""#).expect("parse"),
            "\\E一起看了。\n是个粪作"
        );
    }

    #[test]
    fn rejects_rule_paths_outside_the_data_root() {
        for path in [
            "/etc/passwd",
            "../DataBase.dat",
            "BasicData/../../escape.dat",
            "C:/Windows/System32/config",
            "BasicData//DataBase.dat",
        ] {
            assert!(
                normalise_rule_file(path.to_owned()).is_err(),
                "accepted {path:?}"
            );
        }
        assert_eq!(
            normalise_rule_file("BasicData\\CommonEvent.dat".to_owned()).expect("valid"),
            "BasicData/CommonEvent.dat"
        );
    }

    #[test]
    fn splice_replaces_only_the_recorded_t_str_chunk() {
        let data = b"head\x03\0\0\0ab\0tail";
        let replacement = Replacement {
            start: 4,
            total_len: 7,
            text: "longer 中文".to_owned(),
            kind: RepairKind::Mapped,
            location: "test".to_owned(),
            old: "ab".to_owned(),
        };
        let output = splice_t_strs(data, &[replacement]).expect("splice");
        let mut expected = Vec::new();
        expected.extend_from_slice(b"head");
        expected.extend_from_slice(&(("longer 中文".len() + 1) as u32).to_le_bytes());
        expected.extend_from_slice("longer 中文".as_bytes());
        expected.push(0);
        expected.extend_from_slice(b"tail");
        assert_eq!(output, expected);
    }

    #[test]
    fn clean_command_file_is_idempotent_and_counts_already_clean() {
        let scratch = ScratchDir::new("command-idempotent");
        let Some(root) = stage_data(&scratch, "") else {
            return;
        };
        let path = physical_path(&root, COMMON_EVENT, "");
        let original = fs::read(&path).expect("read staged CommonEvent.dat");
        let spans = common_event_spans(&original);
        let target = clean_choice_span(&spans);
        let replacement = "e2e idempotent choice";
        assert_ne!(target.text, replacement);
        let rule = command_rule(target, sha256(text_payload(&original, target)), replacement);

        let mut first = CleanReport::new(&root, false);
        clean_command_file(
            &root,
            COMMON_EVENT,
            std::slice::from_ref(&rule),
            &[0],
            false,
            &mut first,
            "",
        )
        .expect("first clean-data pass");
        assert_eq!(first.already_clean, 0);
        assert!(
            first.command_repairs.iter().any(|repair| {
                repair.location == span_location(target) && repair.new == replacement
            }),
            "first pass must record the mapped repair"
        );

        let after_first = fs::read(&path).expect("read after first clean-data pass");
        assert_ne!(
            after_first, original,
            "first pass must rewrite the staged file"
        );
        assert_eq!(rewritten_span_text(&after_first, target), replacement);

        let mut second = CleanReport::new(&root, false);
        clean_command_file(
            &root,
            COMMON_EVENT,
            std::slice::from_ref(&rule),
            &[0],
            false,
            &mut second,
            "",
        )
        .expect("second clean-data pass");
        assert_eq!(second.already_clean, 1);
        assert!(
            second.command_repairs.is_empty(),
            "second pass must not rewrite anything"
        );
        assert_eq!(
            fs::read(&path).expect("read after second clean-data pass"),
            after_first
        );
    }

    #[test]
    fn blob_suffix_reads_and_writes_physical_files() {
        let scratch = ScratchDir::new("blob-suffix");
        let Some(root) = stage_data(&scratch, ".blob") else {
            return;
        };
        let blob_path = physical_path(&root, COMMON_EVENT, ".blob");
        let plain_path = physical_path(&root, COMMON_EVENT, "");
        assert!(
            !plain_path.exists(),
            "staging must only hold the .blob image"
        );
        let original = fs::read(&blob_path).expect("read staged CommonEvent.dat.blob");
        let spans = common_event_spans(&original);
        let target = clean_choice_span(&spans);
        let replacement = "e2e blob choice";
        assert_ne!(target.text, replacement);
        let expected = sha256(text_payload(&original, target));
        let rule_map = scratch.path().join("text_cleanup.toml");
        fs::write(&rule_map, command_rule_toml(target, &expected, replacement))
            .expect("write rule map");

        run_inner(&[
            OsString::from("--in"),
            OsString::from(root.display().to_string()),
            OsString::from("--map"),
            OsString::from(rule_map.display().to_string()),
            OsString::from("--blob-suffix"),
            OsString::from(".blob"),
        ])
        .expect("clean-data with --blob-suffix .blob");

        let after = fs::read(&blob_path).expect("read rewritten CommonEvent.dat.blob");
        assert_ne!(after, original, "the .blob image must be rewritten");
        assert_eq!(rewritten_span_text(&after, target), replacement);
        assert!(!plain_path.exists(), "the .dat image must not be created");
        assert!(
            !root
                .join("BasicData/CommonEvent.dat.clean-data.tmp")
                .exists(),
            "atomic write must not reuse the old fixed temporary name"
        );
        assert!(
            clean_data_temp_files(&root.join("BasicData")).is_empty(),
            "atomic write must not leave any unique temporary file behind"
        );
    }

    #[test]
    fn blob_suffix_validation_rejects_ambiguous_extensions() {
        for suffix in ["", ".blob", ".cfb", ".blob-1_2"] {
            assert!(
                validate_blob_suffix(suffix).is_ok(),
                "rejected valid suffix {suffix:?}"
            );
        }
        for suffix in [
            ".",
            "..",
            "...",
            ".blob/evil",
            ".blob\\evil",
            ".blob:stream",
            ".blob extra",
            ".blob\n",
            ".blob\0",
        ] {
            assert!(
                validate_blob_suffix(suffix).is_err(),
                "accepted invalid suffix {suffix:?}"
            );
        }
    }

    #[test]
    fn map_paths_only_maps_files_with_the_physical_blob_suffix() {
        let scratch = ScratchDir::new("blob-map-paths");
        let root = scratch.path().join("Data");
        let maps = root.join("MapData");
        fs::create_dir_all(&maps).expect("create MapData scratch");
        fs::write(maps.join("Alpha.mps.blob"), b"blob").expect("write suffixed map");
        fs::write(maps.join("Beta.mps"), b"plain").expect("write plain map");
        fs::write(maps.join("Gamma.mps.blob.backup"), b"backup").expect("write backup");

        assert_eq!(
            map_paths(&root, ".blob").expect("list suffixed maps"),
            vec!["MapData/Alpha.mps".to_owned()]
        );
        assert_eq!(
            map_paths(&root, "").expect("list plain maps"),
            vec!["MapData/Beta.mps".to_owned()]
        );
    }

    #[test]
    fn write_atomic_unique_temp_names_survive_concurrent_writers() {
        let scratch = ScratchDir::new("write-atomic-concurrent");
        let dir = scratch.path().join("out");
        fs::create_dir_all(&dir).expect("create output scratch");
        let target = dir.join("CommonEvent.dat.blob");
        let payloads: Vec<Vec<u8>> = (0..8u8)
            .map(|index| vec![b'a' + index; 64 * 1024])
            .collect();

        std::thread::scope(|scope| {
            for payload in &payloads {
                let target = target.clone();
                let payload = payload.clone();
                scope.spawn(move || {
                    for _ in 0..8 {
                        write_atomic(&target, &payload).expect("concurrent atomic write");
                    }
                });
            }
        });

        let data = fs::read(&target).expect("read target after concurrent writes");
        assert!(
            payloads.iter().any(|payload| payload == &data),
            "the target must be one complete payload, not an interleaved write"
        );
        assert!(
            clean_data_temp_files(&dir).is_empty(),
            "concurrent writers must not leave temporary files behind"
        );
    }

    #[test]
    fn write_atomic_ignores_the_old_fixed_temp_name() {
        let scratch = ScratchDir::new("write-atomic-fixed-name");
        let dir = scratch.path().join("out");
        fs::create_dir_all(&dir).expect("create output scratch");
        let target = dir.join("CommonEvent.dat");
        let stale = dir.join("CommonEvent.dat.clean-data.tmp");
        fs::write(&stale, b"stale").expect("write stale fixed temp file");

        write_atomic(&target, b"fresh").expect("atomic write");

        assert_eq!(fs::read(&target).expect("read target"), b"fresh");
        assert_eq!(
            fs::read(&stale).expect("read stale temp file"),
            b"stale",
            "the old fixed temp path belongs to someone else and must not be reused"
        );
    }

    #[test]
    fn write_atomic_cleans_up_its_temp_file_when_rename_fails() {
        let scratch = ScratchDir::new("write-atomic-rename-failure");
        let dir = scratch.path().join("out");
        fs::create_dir_all(&dir).expect("create output scratch");
        let target = dir.join("CommonEvent.dat");
        fs::create_dir(&target).expect("make the target a directory");

        let error = write_atomic(&target, b"cannot replace a directory")
            .expect_err("replacing a directory must fail");
        assert!(
            error.contains("cannot replace"),
            "unexpected error: {error}"
        );
        assert!(
            clean_data_temp_files(&dir).is_empty(),
            "a failed rename must remove its temporary file"
        );
    }

    #[test]
    fn rules_cannot_target_non_display_strings() {
        let scratch = ScratchDir::new("non-display");
        let Some(root) = stage_data(&scratch, "") else {
            return;
        };
        let path = physical_path(&root, COMMON_EVENT, "");
        let original = fs::read(&path).expect("read staged CommonEvent.dat");
        let spans = common_event_spans(&original);

        for opcode in [250_u32, 103_u32] {
            let target = spans
                .iter()
                .find(|span| !span.display && span.opcode == opcode && !span.text.is_empty())
                .unwrap_or_else(|| panic!("CommonEvent.dat has no non-display op{opcode} string"));
            let rule = command_rule(
                target,
                sha256(text_payload(&original, target)),
                "e2e must not be written",
            );
            let mut report = CleanReport::new(&root, false);
            let error = clean_command_file(
                &root,
                COMMON_EVENT,
                std::slice::from_ref(&rule),
                &[0],
                false,
                &mut report,
                "",
            )
            .expect_err("non-display target must be rejected");
            assert!(
                error.contains("non-display string"),
                "unexpected rejection: {error}"
            );
            assert!(
                error.contains(&format!("opcode {opcode}")),
                "unexpected rejection: {error}"
            );
            assert_eq!(
                fs::read(&path).expect("read after rejected rule"),
                original,
                "a rejected rule must not modify the file"
            );
        }
    }

    #[test]
    fn command_rule_hash_mismatch_aborts_without_writing() {
        let scratch = ScratchDir::new("command-hash-mismatch");
        let Some(root) = stage_data(&scratch, "") else {
            return;
        };
        let path = physical_path(&root, COMMON_EVENT, "");
        let original = fs::read(&path).expect("read staged CommonEvent.dat");
        let spans = common_event_spans(&original);
        let target = clean_choice_span(&spans);
        let replacement = "e2e hash mismatch replacement";
        assert_ne!(target.text, replacement);
        let rule = command_rule(target, [0_u8; 32], replacement);

        let mut report = CleanReport::new(&root, false);
        let error = clean_command_file(
            &root,
            COMMON_EVENT,
            std::slice::from_ref(&rule),
            &[0],
            false,
            &mut report,
            "",
        )
        .expect_err("hash mismatch must be rejected");
        assert!(error.contains("hash mismatch"), "unexpected error: {error}");
        assert_eq!(
            fs::read(&path).expect("read after hash mismatch"),
            original,
            "a rejected rule must not modify the file"
        );
    }

    #[test]
    fn clean_database_is_idempotent_on_real_database_copy() {
        let scratch = ScratchDir::new("database-idempotent");
        let Some(root) = stage_data(&scratch, "") else {
            return;
        };
        let path = physical_path(&root, DATABASE, "");
        let original = fs::read(&path).expect("read staged DataBase.dat");
        let database = Database::parse(&original).expect("parse staged DataBase.dat");
        let mut found = None;
        'types: for (db_type, table) in database.types.iter().enumerate() {
            for (column, field) in table.fields.iter().enumerate() {
                let FieldKind::Str(slot) = field else {
                    continue;
                };
                for (row, row_data) in table.rows.iter().enumerate() {
                    if let Some(old) = row_data.strings.get(*slot).filter(|text| !text.is_empty()) {
                        found = Some((db_type, row, column, old.clone()));
                        break 'types;
                    }
                }
            }
        }
        let (db_type, row, column, old) = found.expect("DataBase.dat has a non-empty text cell");
        let mut replacement = "e2e database cell".to_owned();
        if replacement == old {
            replacement.push_str(" updated");
        }
        let rule = Rule {
            target: RuleTarget::Database {
                file: DATABASE.to_owned(),
                db_type,
                row,
                column,
            },
            expected_sha256: sha256(old.as_bytes()),
            expected_text: None,
            replacement: replacement.clone(),
        };

        let mut first = CleanReport::new(&root, false);
        clean_database(
            &root,
            DATABASE,
            std::slice::from_ref(&rule),
            &[0],
            false,
            &mut first,
            "",
        )
        .expect("first database clean-data pass");
        assert_eq!(first.already_clean, 0);
        assert_eq!(first.database_repairs.len(), 1);

        let after_first = fs::read(&path).expect("read after first database pass");
        assert_ne!(after_first, original);
        let rewritten = Database::parse(&after_first).expect("parse rewritten DataBase.dat");
        let FieldKind::Str(slot) = rewritten.types[db_type].fields[column] else {
            panic!("database target column stopped being text");
        };
        assert_eq!(
            rewritten.types[db_type].rows[row].strings[slot],
            replacement
        );

        let mut second = CleanReport::new(&root, false);
        clean_database(
            &root,
            DATABASE,
            std::slice::from_ref(&rule),
            &[0],
            false,
            &mut second,
            "",
        )
        .expect("second database clean-data pass");
        assert_eq!(second.already_clean, 1);
        assert!(
            second.database_repairs.is_empty(),
            "second database pass must not rewrite anything"
        );
        assert_eq!(
            fs::read(&path).expect("read after second database pass"),
            after_first
        );
    }
}
