//! Build script for `wolf-shell`.
//!
//! On Windows targets, generates and compiles a Win32 resource script containing:
//! - Application icon (`tools/package/icon_windows.ico`, when present)
//! - Application manifest (`PerMonitorV2` DPI awareness, `longPathAware`, Windows 7–11 compatibility)
//! - `VS_VERSIONINFO` metadata with Simplified Chinese (`0x0804` / `0x04B0`) language block
//!
//! The compiled `.res` file is linked exclusively into the `wolf-shell` binary target via
//! `cargo:rustc-link-arg-bin=wolf-shell=...` so library, test, and non-Windows/Android builds
//! are unaffected.

#![deny(unsafe_code)]

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../tools/package/icon_windows.ico");
    println!("cargo:rerun-if-env-changed=RC_EXE");
    println!("cargo:rerun-if-env-changed=WOLF_REQUIRE_WIN32_RES");
    println!("cargo:rerun-if-env-changed=IMOUTO_PE_VERSION");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = match env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => return,
    };
    let out_dir = match env::var_os("OUT_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => return,
    };

    let require_res = env::var("WOLF_REQUIRE_WIN32_RES")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);

    let icon_rel = Path::new("..")
        .join("..")
        .join("tools")
        .join("package")
        .join("icon_windows.ico");
    let icon_path = normalize_path(&manifest_dir.join(&icon_rel));
    let has_icon = icon_path.is_file();

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86_64".to_owned());
    let Some(rc_tool) = discover_rc_tool(&target_arch) else {
        let msg = "wolf-shell: rc.exe not found; skipping Windows icon/version/manifest resource embedding";
        if require_res {
            panic!("{msg} (WOLF_REQUIRE_WIN32_RES=1)");
        }
        println!("cargo:warning={msg}");
        return;
    };

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let imouto_pe_version = env::var("IMOUTO_PE_VERSION")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    // Numeric core (e.g. "0.2.0" from "0.2.0-dev") keeps FILEVERSION, FileVersion strings and
    // manifest assembly version identical to the package version's numeric prefix.
    let pe_version_owned = match imouto_pe_version.as_deref() {
        Some(v) => pe_numeric_core(v).unwrap_or_else(|| v.to_owned()),
        None => pkg_version,
    };
    let pkg_version = pe_version_owned.as_str();
    let manifest_xml = render_windows_manifest(pkg_version);
    let manifest_path = out_dir.join("wolf_shell.manifest");
    if let Err(err) = fs::write(&manifest_path, manifest_xml.as_bytes()) {
        let msg = format!("wolf-shell: failed to write Windows manifest: {err}");
        if require_res {
            panic!("{msg}");
        }
        println!("cargo:warning={msg}");
        return;
    }

    let rc_content = render_rc_script(
        has_icon.then_some(icon_path.as_path()),
        &manifest_path,
        pkg_version,
    );
    let rc_path = out_dir.join("wolf_shell.rc");
    if let Err(err) = write_utf8_with_bom(&rc_path, &rc_content) {
        let msg = format!("wolf-shell: failed to write Windows .rc script: {err}");
        if require_res {
            panic!("{msg}");
        }
        println!("cargo:warning={msg}");
        return;
    }

    let res_path = out_dir.join("wolf_shell.res");
    let mut cmd = Command::new(&rc_tool.path);
    if !rc_tool.is_llvm_rc {
        cmd.arg("/nologo");
    }
    cmd.arg("/c")
        .arg("65001")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path);

    match cmd.output() {
        Ok(output) if output.status.success() && res_path.is_file() => {
            println!("cargo:rustc-link-arg-bin=wolf-shell={}", res_path.display());
        }
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg = format!(
                "wolf-shell: {} failed (status {}): {} {}",
                rc_tool.path.display(),
                output.status,
                stdout.trim(),
                stderr.trim()
            );
            if require_res {
                panic!("{msg}");
            }
            println!("cargo:warning={msg}");
        }
        Err(err) => {
            let msg = format!(
                "wolf-shell: failed to invoke {}: {err}",
                rc_tool.path.display()
            );
            if require_res {
                panic!("{msg}");
            }
            println!("cargo:warning={msg}");
        }
    }
}

struct RcTool {
    path: PathBuf,
    is_llvm_rc: bool,
}

fn discover_rc_tool(target_arch: &str) -> Option<RcTool> {
    if let Some(explicit) = env::var_os("RC_EXE").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(explicit);
        if candidate.is_file() {
            return Some(RcTool {
                is_llvm_rc: is_llvm_rc_name(&candidate),
                path: candidate,
            });
        }
    }

    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            for name in ["rc.exe", "rc", "llvm-rc.exe", "llvm-rc"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(RcTool {
                        is_llvm_rc: is_llvm_rc_name(&candidate),
                        path: candidate,
                    });
                }
            }
        }
    }

    let kit_arch = match target_arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    };
    let mut arch_candidates = vec![kit_arch];
    if kit_arch != "x64" {
        arch_candidates.push("x64");
    }

    let mut kit_roots: Vec<PathBuf> = Vec::new();
    if let Some(pf86) = env::var_os("ProgramFiles(x86)").filter(|v| !v.is_empty()) {
        kit_roots.push(
            PathBuf::from(pf86)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    }
    let default_kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if !kit_roots.contains(&default_kits) {
        kit_roots.push(default_kits);
    }

    for kits_bin in kit_roots {
        let Ok(entries) = fs::read_dir(&kits_bin) else {
            continue;
        };
        let mut versions: Vec<(Vec<u32>, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let path = entry.path();
                if !path.is_dir() {
                    return None;
                }
                let name = entry.file_name();
                let key = parse_dotted_version(name.to_str()?)?;
                Some((key, path))
            })
            .collect();
        versions.sort_by(|a, b| b.0.cmp(&a.0));

        for (_, ver_dir) in versions {
            for arch in &arch_candidates {
                let candidate = ver_dir.join(arch).join("rc.exe");
                if candidate.is_file() {
                    return Some(RcTool {
                        path: candidate,
                        is_llvm_rc: false,
                    });
                }
            }
        }
    }

    None
}

fn is_llvm_rc_name(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("llvm-rc"))
}

fn parse_dotted_version(name: &str) -> Option<Vec<u32>> {
    let parts: Vec<u32> = name
        .split('.')
        .map(|part| part.parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then_some(parts)
}

fn parse_semver_quad(version: &str) -> (u16, u16, u16, u16) {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major, minor, patch, 0)
}

fn pe_numeric_core(raw: &str) -> Option<String> {
    let core = raw.trim().split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        Some(parts.join("."))
    } else {
        None
    }
}

/// Lexically resolves `.` and `..` without introducing Windows `\\?\` verbatim prefixes
/// (which `rc.exe` rejects in quoted resource paths).
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn escape_rc_string(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 8);
    for ch in raw.chars() {
        match ch {
            '\\' => escaped.push_str(r"\\"),
            '"' => escaped.push_str(r#""""#),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn render_rc_script(icon_path: Option<&Path>, manifest_path: &Path, pkg_version: &str) -> String {
    let (v_maj, v_min, v_pat, v_bld) = parse_semver_quad(pkg_version);
    let version_escaped = escape_rc_string(pkg_version);
    let manifest_escaped = escape_rc_string(&manifest_path.to_string_lossy());

    let mut rc = String::new();
    rc.push_str("#pragma code_page(65001)\r\n\r\n");
    // Neutral language for icon and manifest resources so Windows selects them under any locale.
    rc.push_str("LANGUAGE 0x00, 0x00\r\n");
    if let Some(icon) = icon_path {
        let icon_escaped = escape_rc_string(&icon.to_string_lossy());
        rc.push_str(&format!("1 ICON \"{icon_escaped}\"\r\n"));
    }
    rc.push_str(&format!("1 24 \"{manifest_escaped}\"\r\n\r\n"));

    // Simplified Chinese (LANG_CHINESE = 0x04, SUBLANG_CHINESE_SIMPLIFIED = 0x02 -> 0x0804).
    rc.push_str("LANGUAGE 0x04, 0x02\r\n");
    rc.push_str(&format!(
        "1 VERSIONINFO\r\n\
         FILEVERSION {v_maj},{v_min},{v_pat},{v_bld}\r\n\
         PRODUCTVERSION {v_maj},{v_min},{v_pat},{v_bld}\r\n\
         FILEFLAGSMASK 0x3fL\r\n\
         FILEFLAGS 0x0L\r\n\
         FILEOS 0x40004L\r\n\
         FILETYPE 0x1L\r\n\
         FILESUBTYPE 0x0L\r\n\
         BEGIN\r\n\
             BLOCK \"StringFileInfo\"\r\n\
             BEGIN\r\n\
                 BLOCK \"080404B0\"\r\n\
                 BEGIN\r\n\
                     VALUE \"CompanyName\", \"Inusuku\\0\"\r\n\
                     VALUE \"FileDescription\", \"妹！生活 ～単色～\\0\"\r\n\
                     VALUE \"FileVersion\", \"{version_escaped}\\0\"\r\n\
                     VALUE \"InternalName\", \"wolf-shell\\0\"\r\n\
                     VALUE \"OriginalFilename\", \"Imouto Life.exe\\0\"\r\n\
                     VALUE \"ProductName\", \"妹！生活 ～単色～\\0\"\r\n\
                     VALUE \"ProductVersion\", \"{version_escaped}\\0\"\r\n\
                 END\r\n\
             END\r\n\
             BLOCK \"VarFileInfo\"\r\n\
             BEGIN\r\n\
                 VALUE \"Translation\", 0x0804, 1200\r\n\
             END\r\n\
         END\r\n"
    ));
    rc
}

fn write_utf8_with_bom(path: &Path, content: &str) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(3 + content.len());
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(content.as_bytes());
    fs::write(path, bytes)
}

fn render_windows_manifest(pkg_version: &str) -> String {
    let (v_maj, v_min, v_pat, v_bld) = parse_semver_quad(pkg_version);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Inusuku.ImoutoLifeMonochrome" version="{v_maj}.{v_min}.{v_pat}.{v_bld}" processorArchitecture="*"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 and Windows 11 -->
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
      <!-- Windows 8.1 -->
      <supportedOS Id="{{1f676c76-80e1-4239-95bb-83d0f6d0da78}}"/>
      <!-- Windows 8 -->
      <supportedOS Id="{{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}}"/>
      <!-- Windows 7 -->
      <supportedOS Id="{{35138b9a-5d96-4fbd-8e2d-a2440225f93a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#
    )
}
