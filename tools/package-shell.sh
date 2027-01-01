#!/usr/bin/env bash
# tools/package-shell.sh - standalone single-executable Windows portable packager for wolf-shell.
#
# Produces a single-exe portable release without wolf-launcher:
#   <out-dir>/
#     ImoutoLife-<version>-shell-windows-amd64/
#       Imouto Life.exe      (target/release-dist/wolf-shell.exe)
#       Data/                (clean release allowlist + retail Save/System.sav, zero SaveData*.sav)
#       PLAYER_GUIDE.md      (if present)
#       README.md            (if present)
#       LICENSE              (if present)
#     ImoutoLife-<version>-shell-windows-amd64.zip
#     ImoutoLife-<version>-shell-windows-amd64-setup.exe  (optional, with --nsis)
#     SHA256SUMS.txt         (LF, double-space SHA-256 manifest)
#
# Usage:
#   bash tools/package-shell.sh [--version V] [--data-root DIR] [--out-dir DIR]
#                               [--system-save FILE] [--exe FILE] [--pack-media]
#                               [--delta-src DIR] [--no-delta] [--media-raw FILE]
#                               [--media-pack FILE] [--nsis] [--makensis FILE]
#                               [--force] [--skip-build] [--dry-run] [-h|--help]
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
WORK_OUT_ROOT="$(realpath -m -- "$REPO/work/out")"
DIST_ROOT="$(realpath -m -- "$REPO/dist")"

VERSION=""
DATA_ROOT="work/Data"
OUT_DIR=""
SYSTEM_SAVE_OPT=""
SHELL_BIN_OPT=""
PACK_MEDIA=0
DELTA_SRC_OPT=""
DELTA_SRC=""
NO_DELTA=0
MEDIA_RAW_BIN_OPT=""
MEDIA_RAW_TOOL=""
MEDIA_PACK_BIN_OPT=""
MEDIA_PACK_TOOL=""
TMP_MEDIA_DIR=""
TMP_NSI_TEMPLATE=""
MAKE_NSIS=0
MAKENSIS_OPT=""
MAKENSIS=""
MANIFEST="$REPO/tools/package/release-data.manifest"
RELEASE_DATA_TOOL="$REPO/tools/package/release_data.py"
DELTA_MEDIA_TOOL="${DELTA_MEDIA_TOOL:-$REPO/tools/package/delta_media.py}"
RELEASE_AUDIT_TOOL="$REPO/tools/release_audit.py"
NSIS_RENDERER="$REPO/tools/package/render_nsis.py"
SETUP_ICON="$REPO/tools/package/icon_windows.ico"
INTEGRITY_FIXER="$REPO/tools/package/normalize_windows_integrity.sh"
APP_NAME="妹！生活 ～单色～"
APP_PUBLISHER="Inusuku"
APP_COPYRIGHT="Copyright (c) 2026 Inusuku"
SKIP_BUILD=0
DRY_RUN=0
FORCE=0

MEDIA_PREFIXES=(
    "Picture"
    "cg"
    "BGM"
    "SE"
    "CharaChip"
    "SystemFile"
    "BalloonBase_CafeLatte"
)

usage() {
    cat <<'USAGE'
Usage: tools/package-shell.sh [options]

  --version <ver>       Package version (default: [workspace.package] in Cargo.toml);
                        when building (not --skip-build/--exe), also sets IMOUTO_PE_VERSION
                        so PE FileVersion/ProductVersion match the numeric prefix
  --data-root <dir>     Game data root directory (default: work/Data)
  --out-dir <dir>       Output directory (default: dist/<version>/windows)
  --system-save <file>  Clean System.sav template (default: work/out/retail_saves/System.sav,
                        falling back to <data-root>/Save/System.sav)
  --exe <path>          Executable to package (default: target/release-dist/wolf-shell.exe;
                        implies skipping cargo build)
  --pack-media          Pack media prefixes into a temporary lossless Data/media.pak
                        using delta_media.py (VP8L + WOLFDLT1 Modes 1-3, strict T=0)
                        unless --no-delta is passed (reuses <data-root>/media.pak if
                        it already exists)
  --delta-src <dir>     Reuse an existing lossless delta staging tree named media-src
                        (runs delta_media.py --verify-only without re-encoding;
                        cannot be combined with --no-delta)
  --media-raw <path>    media-raw binary path for canonical RGBA decoding
                        (default: MEDIA_RAW_BIN, target/debug/media-raw(.exe),
                        target/release/media-raw(.exe), target/release-dist/media-raw(.exe),
                        PATH, or auto-built via cargo -p wolf-game --bin media-raw)
  --no-delta            Skip lossless delta_media.py staging and pack raw media directly
                        from --data-root (cannot be combined with --delta-src)
  --media-pack <path>   media-pack binary path (default: MEDIA_PACK_BIN,
                        target/release-dist/media-pack(.exe), target/debug/media-pack(.exe),
                        PATH, or auto-built via cargo -p wolf-format --bin media-pack)
  --nsis                Also build Windows NSIS installer
                        (ImoutoLife-<ver>-shell-windows-amd64-setup.exe)
  --makensis <path>     NSIS compiler path (default: MAKENSIS_BIN, bundled NSIS, or PATH)
  --force               Replace an existing staging directory after confirming it has no
                        player saves, backups or non-retail System.sav
  --skip-build          Reuse existing target/release-dist/wolf-shell.exe without rebuilding
  --dry-run             Print planned build/stage/zip/nsis/audit steps without writing files
  -h, --help            Show this help message
USAGE
}

die() {
    echo "error: $*" >&2
    exit 1
}

is_windows_host() {
    case "$(uname -s 2>/dev/null || true)" in
        MINGW*|MSYS*|CYGWIN*) return 0 ;;
        *) return 1 ;;
    esac
}

require_under_work_out() {
    local label="$1"
    local raw="$2"
    if [ -L "$raw" ]; then
        die "refusing $label through symbolic link: $raw"
    fi
    local target
    target="$(realpath -m -- "$raw")"
    local work_cmp="$WORK_OUT_ROOT"
    local dist_cmp="$DIST_ROOT"
    local target_cmp="$target"
    if is_windows_host; then
        work_cmp="$(printf '%s' "$WORK_OUT_ROOT" | tr '[:upper:]' '[:lower:]')"
        dist_cmp="$(printf '%s' "$DIST_ROOT" | tr '[:upper:]' '[:lower:]')"
        target_cmp="$(printf '%s' "$target" | tr '[:upper:]' '[:lower:]')"
    fi
    local matched_root=""
    case "$target_cmp" in
        "$work_cmp"|"$work_cmp/")
            die "refusing $label at work/out root: $target" ;;
        "$dist_cmp"|"$dist_cmp/")
            die "refusing $label at dist root: $target" ;;
        "$work_cmp/"*)
            matched_root="$work_cmp" ;;
        "$dist_cmp/"*)
            matched_root="$dist_cmp" ;;
        *)
            die "refusing $label outside dist or work/out: $target" ;;
    esac
    local probe="$raw"
    while [ "$probe" != "/" ] && [ "$probe" != "." ]; do
        if [ -L "$probe" ]; then
            die "refusing $label via symbolic link ancestor: $probe"
        fi
        local probe_resolved probe_cmp
        probe_resolved="$(realpath -m -- "$probe")"
        probe_cmp="$probe_resolved"
        if is_windows_host; then
            probe_cmp="$(printf '%s' "$probe_resolved" | tr '[:upper:]' '[:lower:]')"
        fi
        [ "$probe_cmp" = "$matched_root" ] && break
        local next
        next="$(dirname -- "$probe")"
        [ "$next" = "$probe" ] && break
        probe="$next"
    done
}

safe_rm_rf() {
    require_under_work_out "deletion" "$1"
    local resolved
    resolved="$(realpath -m -- "$1")"
    rm -rf -- "$resolved"
}

cleanup() {
    if [ -n "$TMP_MEDIA_DIR" ] && { [ -d "$TMP_MEDIA_DIR" ] || [ -L "$TMP_MEDIA_DIR" ]; }; then
        if [ -L "$TMP_MEDIA_DIR" ]; then
            echo "warning: refusing to remove symbolic link temp dir: $TMP_MEDIA_DIR" >&2
        else
            safe_rm_rf "$TMP_MEDIA_DIR"
        fi
    fi
    if [ -n "$TMP_NSI_TEMPLATE" ] && [ -f "$TMP_NSI_TEMPLATE" ]; then
        rm -f -- "$TMP_NSI_TEMPLATE"
    fi
}
trap cleanup EXIT

write_shell_nsis_template() {
    local dst="$1"
    cat >"$dst" <<'EOF'
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
SetCompressorDictSize 64
XPStyle on

!include "MUI2.nsh"
!include "FileFunc.nsh"

!define APP_NAME "@APP_NAME@"
!define APP_VERSION "@APP_VERSION@"
!define APP_VERSION4 "@APP_VERSION4@"
!define APP_PUBLISHER "@PUBLISHER@"
!define APP_COPYRIGHT "@COPYRIGHT@"
!define SOURCE_DIR "@SOURCE_DIR@"
!define OUTPUT_FILE "@OUTPUT_FILE@"
!define SETUP_ICON "@SETUP_ICON@"
!define APP_REG_KEY "Software\Imouto Life\Shell"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life"

Name "${APP_NAME}"
Caption "${APP_NAME} 安装程序"
OutFile "${OUTPUT_FILE}"
; An empty initial path distinguishes an explicit /D= from the computed default.
InstallDir ""
Var LegacyDir
RequestExecutionLevel user
BrandingText "${APP_NAME}"
Icon "${SETUP_ICON}"
UninstallIcon "${SETUP_ICON}"

VIProductVersion "${APP_VERSION4}"
VIAddVersionKey /LANG=2052 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey /LANG=2052 "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "${APP_COPYRIGHT}"
VIAddVersionKey /LANG=2052 "FileVersion" "${APP_VERSION4}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${APP_VERSION4}"
!ifdef IMOUTO_PACKAGE_ID
VIAddVersionKey /LANG=2052 "Comments" "${IMOUTO_PACKAGE_ID} ${IMOUTO_ZIP_SHA256}"
!endif

!define MUI_ABORTWARNING
!define MUI_ICON "${SETUP_ICON}"
!define MUI_UNICON "${SETUP_ICON}"
!define MUI_WELCOMEPAGE_TITLE "欢迎安装 ${APP_NAME}"
!define MUI_WELCOMEPAGE_TEXT "安装程序将把游戏安装到您选择的文件夹。$\r$\n$\r$\n游戏存档保存在当前用户的本地应用数据目录中。"
!define MUI_DIRECTORYPAGE_TEXT_TOP "检测到旧版时，请保留原安装目录，首次启动将校验并迁移存档。全新安装会在所选位置下建立「${APP_NAME}」文件夹。"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Imouto Life.exe"
!define MUI_FINISHPAGE_RUN_TEXT "启动 ${APP_NAME}"

!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE EnsureGameFolder
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

; Every ancestor must stay on the selected volume and outside directory junctions.
!macro CheckInstallPath path failure
    ClearErrors
    ; The NSIS GetFullPathName instruction can fail on paths that do not yet exist.
    StrCpy $R0 "${path}"
    System::Call 'kernel32::GetFullPathNameW(w R0, i ${NSIS_MAX_STRLEN}, w .R1, p 0) i .R3'
    StrCmp $R3 0 ${failure}
    IntCmp $R3 ${NSIS_MAX_STRLEN} ${failure} 0 ${failure}
    StrCmp $R1 "${path}" 0 ${failure}
    ${GetRoot} "$R1" $R2
    StrCmp $R2 "" ${failure}
    StrCmp $R1 "$R2" ${failure}
    StrCmp $R1 "$R2\" ${failure}
    check_parent:
    ${GetFileAttributes} "$R1" "REPARSE_POINT" $3
    StrCmp $3 1 ${failure}
    ClearErrors
    ${GetParent} "$R1" $R1
    StrCmp $R1 "" ${failure}
    StrCmp $R1 "$R2" 0 check_parent
    ClearErrors
!macroend

Function CheckLegacyDir
    StrCmp $0 "" done
    !insertmacro CheckInstallPath "$0" invalid_path
    IfFileExists "$0\Imouto Life.exe" 0 check_saves
    IfFileExists "$0\bin\wolf_gdext.dll" found
    IfFileExists "$0\Data\BasicData\Game.dat" found
    check_saves:
    IfFileExists "$0\Data\Save\*.sav*" found
    IfFileExists "$0\Data\Save\.imouto-*" found
    IfFileExists "$0\Data\Save-backup-*" found
    IfFileExists "$0\.save-keep" 0 done
    found:
    ; A stale registry path with only generic WOLF data is unsafe to overwrite.
    IfFileExists "$0\Imouto Life.exe" identified
    ${GetFileName} "$0" $1
    StrCmp $1 "${APP_NAME} Godot" identified
    MessageBox MB_OK|MB_ICONSTOP "旧版安装记录指向 $0。该目录仍有存档或恢复文件，但缺少游戏程序。请先备份并核对目录，再重试安装。" /SD IDOK
    Abort
    identified:
    StrCpy $LegacyDir "$0"
    Goto done
    invalid_path:
    MessageBox MB_OK|MB_ICONSTOP "旧版安装路径无效，或经过目录联接点。请先核对 $0，已停止安装。" /SD IDOK
    Abort
    done:
FunctionEnd

Function CheckUpgradePath
    StrCmp $LegacyDir "" done
    StrCmp $INSTDIR $LegacyDir done
    MessageBox MB_OK|MB_ICONSTOP "检测到旧版存档目录 $LegacyDir\Data\Save。请保留原安装目录完成升级，首次启动会校验并迁移存档。请勿运行旧版卸载程序。" /SD IDOK
    Abort
    done:
FunctionEnd

Function RetireLegacyRegistration
    ; Retire only records that still point to this successfully upgraded directory.
    ReadRegStr $0 HKCU "Software\Imouto Life\Godot" "InstallDir"
    StrCmp $0 $INSTDIR 0 check_uninstall_record
    ClearErrors
    DeleteRegKey HKCU "Software\Imouto Life\Godot"
    IfErrors failed
    check_uninstall_record:
    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot" "InstallLocation"
    StrCmp $0 $INSTDIR 0 done
    ClearErrors
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot"
    IfErrors failed
    done:
    ClearErrors
    Return
    failed:
    SetErrors
FunctionEnd

Function .onInit
    ReadRegStr $0 HKCU "Software\Imouto Life\Godot" "InstallDir"
    Call CheckLegacyDir
    StrCmp $LegacyDir "" 0 selected
    ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot" "InstallLocation"
    Call CheckLegacyDir
    StrCmp $LegacyDir "" 0 selected
    StrCpy $0 "$LOCALAPPDATA\Programs\${APP_NAME} Godot"
    Call CheckLegacyDir
    selected:
    StrCmp $INSTDIR "" 0 check_path
    StrCpy $INSTDIR "$LegacyDir"
    StrCmp $INSTDIR "" 0 check_path
    ReadRegStr $INSTDIR HKCU "${APP_REG_KEY}" "InstallDir"
    StrCmp $INSTDIR "" 0 check_path
    StrCpy $INSTDIR "$LOCALAPPDATA\Programs\${APP_NAME}"
    check_path:
    Call CheckUpgradePath
    ClearErrors
FunctionEnd

Function EnsureGameFolder
    Call CheckUpgradePath
    StrCmp $LegacyDir "" 0 done
    ${GetFileName} "$INSTDIR" $R0
    StrCmp $R0 "${APP_NAME}" done
    StrCpy $R1 "$INSTDIR" 1 -1
    StrCmp $R1 "\" 0 append
    StrCpy $INSTDIR "$INSTDIR" -1
    append:
    StrCpy $INSTDIR "$INSTDIR\${APP_NAME}"
    done:
FunctionEnd

Section "游戏文件" SEC_GAME
    SectionIn RO
    SetShellVarContext current
    SetOverwrite try
    !insertmacro CheckInstallPath "$INSTDIR" install_failed
    @CHECK_INSTALL_DIRS@

    ; An interrupted legacy install may have left the only system save elsewhere.
    IfFileExists "$INSTDIR\Data\Save\System.sav\*.*" install_failed
    IfFileExists "$INSTDIR\Data\Save\System.sav" system_ready
    IfFileExists "$INSTDIR\.save-keep" recovery_required
    IfFileExists "$INSTDIR\Data\Save-backup-*" recovery_required
    IfFileExists "$INSTDIR\Data\Save\System.sav.*" recovery_required
    IfFileExists "$INSTDIR\Data\Save\.imouto-import-*" recovery_required
    IfFileExists "$INSTDIR\Data\Save\.imouto-migration-pending" recovery_required

    ; Rename without /REBOOTOK publishes a complete seed only if the target is still absent.
    ClearErrors
    CreateDirectory "$INSTDIR\Data\Save"
    IfErrors install_failed
    GetTempFileName $1 "$INSTDIR\Data\Save"
    IfErrors install_failed
    File /oname=$1 "${SOURCE_DIR}\Data\Save\System.sav"
    IfErrors install_failed
    Rename "$1" "$INSTDIR\Data\Save\System.sav"
    IfErrors install_failed

    system_ready:
    ClearErrors
    SetOutPath "$INSTDIR"
    IfErrors install_failed
    ; Both generations' uninstall entries point here. Never publish a partial uninstaller.
    GetTempFileName $1 "$INSTDIR"
    IfErrors install_failed
    WriteUninstaller "$1"
    IfErrors uninstaller_failed
    StrCpy $2 "$INSTDIR\uninstall.exe"
    System::Call 'kernel32::MoveFileExW(w r1, w r2, i 1) i .r3'
    StrCmp $3 0 uninstaller_failed

    FileOpen $0 "$INSTDIR\.imouto-installed" w
    IfErrors install_failed
    FileClose $0
    @INSTALL_PAYLOAD@
    SetOutPath "$INSTDIR"
    IfErrors install_failed

    WriteRegStr HKCU "${APP_REG_KEY}" "InstallDir" "$INSTDIR"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\Imouto Life.exe,0"
    WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
    IfErrors install_failed
    Call RetireLegacyRegistration
    IfErrors install_failed
    Goto install_done

    recovery_required:
        Abort "旧版系统档缺失。请先备份并核对 $INSTDIR\.save-keep、Data\Save 和 Data\Save-backup-* 中的待恢复文件，再重试安装。"
    uninstaller_failed:
        Delete "$1"
    install_failed:
        Abort "安装未完成。请关闭游戏，检查 $INSTDIR 的写入权限和剩余空间后重试。旧存档和备份保留在原处。"
    install_done:
SectionEnd

Section "开始菜单快捷方式" SEC_STARTMENU
    SetShellVarContext current
    ClearErrors
    CreateDirectory "$SMPROGRAMS\${APP_NAME}"
    IfErrors startmenu_done
    CreateShortCut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\Imouto Life.exe" "" "$INSTDIR\Imouto Life.exe" 0
    CreateShortCut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe"
    startmenu_done:
SectionEnd

Section /o "桌面快捷方式" SEC_DESKTOP
    SetShellVarContext current
    ClearErrors
    CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\Imouto Life.exe" "" "$INSTDIR\Imouto Life.exe" 0
    IfErrors desktop_done
    desktop_done:
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
    !insertmacro MUI_DESCRIPTION_TEXT ${SEC_GAME} "游戏主程序与发行数据。"
    !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTMENU} "在开始菜单中创建游戏和卸载快捷方式。"
    !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "在桌面上创建游戏快捷方式。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
    SetShellVarContext current
    !insertmacro CheckInstallPath "$INSTDIR" uninstall_failed
    @CHECK_UNINSTALL_DIRS@
    ClearErrors
    @UNINSTALL_PAYLOAD@

    ; Non-empty directories must stay in place.
    ClearErrors
    Delete "$INSTDIR\.imouto-installed"
    IfErrors uninstall_failed
    Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
    Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
    RMDir "$SMPROGRAMS\${APP_NAME}"
    Delete "$DESKTOP\${APP_NAME}.lnk"

    Delete "$INSTDIR\uninstall.exe"
    DeleteRegKey HKCU "${UNINST_KEY}"
    DeleteRegKey HKCU "${APP_REG_KEY}"
    RMDir "$INSTDIR"
    Goto uninstall_done
    uninstall_failed:
        Abort "卸载未完成。请关闭游戏，检查 $INSTDIR 的写入权限后重试。旧存档和备份保留在原处。"
    uninstall_done:
SectionEnd
EOF
    # Install and remove exactly the same files. NSIS File /r only reports failure after
    # attempting the entire tree, which can overwrite later files after an earlier error.
    "$PYTHON_BIN" - "$(py_path "$dst")" "$(py_path "$STAGE_DIR")" "$(py_path "$MANIFEST")" <<'PY'
import os
import sys
from pathlib import Path, PureWindowsPath

template, stage, manifest = map(Path, sys.argv[1:])
allowed = {"Imouto Life.exe", "PLAYER_GUIDE.md", "README.md", "LICENSE", "Data/media.pak"}
allowed.update("Data/" + entry for entry in manifest.read_text(encoding="utf-8").splitlines())
files = []
dirs = set()
for file in sorted(stage.rglob("*")):
    if not file.is_file():
        continue
    rel = file.relative_to(stage)
    name = rel.as_posix()
    if name == "Data/Save/System.sav":
        continue
    if (name not in allowed or name.casefold().startswith("data/save")
            or any(c in name for c in '"$*?@\\:\r\n')):
        raise SystemExit(f"invalid NSIS payload path: {rel}")
    files.append(PureWindowsPath(rel))
    dirs.update(PureWindowsPath(d) for d in rel.parents if d.parts)

# Refuse junctions that could redirect writes or removals into a sibling backup.
def check_dirs(paths, failure):
    for directory in sorted(paths):
        yield f'${{GetFileAttributes}} "$INSTDIR\\{directory}" "REPARSE_POINT" $3'
        yield f'StrCmp $3 1 {failure}'
        yield 'ClearErrors'

install, uninstall = [], []
parent = PureWindowsPath(".")
for file in sorted(files, key=lambda p: (p.name != "Imouto Life.exe", p.parent.parts, p.name)):
    if file.parent != parent:
        parent = file.parent
        install.extend([f'SetOutPath "$INSTDIR\\{parent}"', "IfErrors install_failed"])
    install.extend([f'File "${{SOURCE_DIR}}\\{file}"', "IfErrors install_failed"])
    uninstall.extend([f'Delete "$INSTDIR\\{file}"', "IfErrors uninstall_failed"])
uninstall.extend(f'RMDir "$INSTDIR\\{d}"' for d in sorted(dirs, reverse=True))

text = template.read_text(encoding="utf-8")
for marker, lines in (
    ("@CHECK_INSTALL_DIRS@", check_dirs(dirs | {PureWindowsPath("Data/Save")}, "install_failed")),
    ("@CHECK_UNINSTALL_DIRS@", check_dirs(dirs, "uninstall_failed")),
    ("@INSTALL_PAYLOAD@", install),
    ("@UNINSTALL_PAYLOAD@", uninstall),
):
    if text.count(marker) != 1:
        raise SystemExit(f"invalid NSIS template: {marker}")
    text = text.replace(marker, "\n    ".join(lines))
temp = template.with_name(template.name + ".new")
with temp.open("x", encoding="utf-8", newline="") as stream:
    stream.write(text)
os.replace(temp, template)
PY
}

need_arg() {
    if [ "$#" -lt 2 ] || [ -z "$2" ]; then
        echo "option requires a non-empty value: $1" >&2
        exit 2
    fi
}

validate_version() {
    local version="$1"
    case "$version" in
        ''|*..*|*[!0-9A-Za-z._+-]*)
            die "invalid version: $version (expected ^[0-9A-Za-z][0-9A-Za-z._+-]*$)" ;;
    esac
    case "$version" in
        [0-9A-Za-z]*) ;;
        *) die "invalid version: $version (expected ^[0-9A-Za-z][0-9A-Za-z._+-]*$)" ;;
    esac
}

find_python() {
    local candidate
    for candidate in "${PYTHON_BIN:-}" "${PYTHON:-}" python3 python; do
        [ -n "$candidate" ] || continue
        if command -v "$candidate" >/dev/null 2>&1; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

abs_path() {
    local raw="$1"
    local path
    if command -v cygpath >/dev/null 2>&1; then
        raw="$(cygpath -u "$raw")"
    fi
    case "$raw" in
        /*) path="$raw" ;;
        *) path="$REPO/$raw" ;;
    esac
    realpath -m -- "$path"
}

py_path() {
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -w "$1"
    else
        printf '%s\n' "$1"
    fi
}

verify_retail_system() {
    "$PYTHON_BIN" -I -B -S - "$(py_path "$1")" <<'PY'
import sys
from pathlib import Path

sys.path.insert(0, str(Path("tools/package").resolve()))
from build_manifest import RETAIL_SYSTEM, hash_file

system = Path(sys.argv[1])
if not system.is_file() or hash_file(system) != RETAIL_SYSTEM:
    raise SystemExit("error: System.sav SHA-256 does not match the retail template")
PY
}

normalize_exe_integrity() {
    local target="$1"
    if is_windows_host && [ -f "$INTEGRITY_FIXER" ]; then
        bash "$INTEGRITY_FIXER" "$target"
    fi
}

find_media_pack_bin() {
    local candidate
    if [ -n "$MEDIA_PACK_BIN_OPT" ]; then
        candidate="$(abs_path "$MEDIA_PACK_BIN_OPT")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    if [ -n "${MEDIA_PACK_BIN:-}" ]; then
        candidate="$(abs_path "$MEDIA_PACK_BIN")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    for candidate in \
        "$REPO/target/release-dist/media-pack.exe" \
        "$REPO/target/release-dist/media-pack" \
        "$REPO/target/debug/media-pack.exe" \
        "$REPO/target/debug/media-pack"
    do
        if [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    candidate="$(command -v media-pack.exe 2>/dev/null || command -v media-pack 2>/dev/null || true)"
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
        printf '%s\n' "$candidate"
        return 0
    fi
    return 1
}

find_media_raw_bin() {
    local candidate
    if [ -n "$MEDIA_RAW_BIN_OPT" ]; then
        candidate="$(abs_path "$MEDIA_RAW_BIN_OPT")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    if [ -n "${MEDIA_RAW_BIN:-}" ]; then
        candidate="$(abs_path "$MEDIA_RAW_BIN")"
        [ -f "$candidate" ] && [ -x "$candidate" ] || return 1
        printf '%s\n' "$candidate"
        return 0
    fi
    for candidate in \
        "$REPO/target/debug/media-raw.exe" \
        "$REPO/target/debug/media-raw" \
        "$REPO/target/release/media-raw.exe" \
        "$REPO/target/release/media-raw" \
        "$REPO/target/release-dist/media-raw.exe" \
        "$REPO/target/release-dist/media-raw"
    do
        if [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    candidate="$(command -v media-raw.exe 2>/dev/null || command -v media-raw 2>/dev/null || true)"
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
        printf '%s\n' "$candidate"
        return 0
    fi
    return 1
}

find_makensis() {
    local bundled candidate
    if [ -n "$MAKENSIS_OPT" ]; then
        candidate="$(abs_path "$MAKENSIS_OPT")"
        [ -x "$candidate" ] || return 1
        MAKENSIS="$candidate"
        return 0
    fi
    if [ -n "${MAKENSIS_BIN:-}" ]; then
        candidate="$(abs_path "$MAKENSIS_BIN")"
        [ -x "$candidate" ] || return 1
        MAKENSIS="$candidate"
        return 0
    fi
    bundled="$(printf '%s\n' "$REPO"/work/out/tools/nsis-*/nsis-*/makensis.exe 2>/dev/null |
        LC_ALL=C sort -V | tail -n 1 || true)"
    for candidate in \
        "$bundled" \
        "/c/Program Files (x86)/NSIS/makensis.exe" \
        "/c/Program Files/NSIS/makensis.exe"
    do
        [ -n "$candidate" ] || continue
        if [ -x "$candidate" ]; then
            MAKENSIS="$candidate"
            return 0
        fi
    done
    candidate="$(command -v makensis.exe 2>/dev/null || command -v makensis 2>/dev/null || true)"
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
        MAKENSIS="$candidate"
        return 0
    fi
    return 1
}

check_makensis() {
    if ! find_makensis; then
        echo "error: --nsis requested, but NSIS compiler (makensis / makensis.exe) was not found." >&2
        echo "       Install NSIS or pass --makensis PATH / set MAKENSIS_BIN." >&2
        return 1
    fi
    MAKENSIS_VERSION="$("$MAKENSIS" -VERSION 2>/dev/null | head -n 1 | tr -d '\r' || true)"
    echo "    makensis    : $MAKENSIS (${MAKENSIS_VERSION:-unknown})"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --version=*)     VERSION="${1#*=}"; [ -n "$VERSION" ] || die "--version requires a value"; shift ;;
        --version)       need_arg "$@"; VERSION="$2"; shift 2 ;;
        --data-root=*)   DATA_ROOT="${1#*=}"; [ -n "$DATA_ROOT" ] || die "--data-root requires a value"; shift ;;
        --data-root)     need_arg "$@"; DATA_ROOT="$2"; shift 2 ;;
        --out-dir=*)     OUT_DIR="${1#*=}"; [ -n "$OUT_DIR" ] || die "--out-dir requires a value"; shift ;;
        --out-dir)       need_arg "$@"; OUT_DIR="$2"; shift 2 ;;
        --system-save=*) SYSTEM_SAVE_OPT="${1#*=}"; [ -n "$SYSTEM_SAVE_OPT" ] || die "--system-save requires a value"; shift ;;
        --system-save)   need_arg "$@"; SYSTEM_SAVE_OPT="$2"; shift 2 ;;
        --exe=*)         SHELL_BIN_OPT="${1#*=}"; [ -n "$SHELL_BIN_OPT" ] || die "--exe requires a value"; shift ;;
        --exe)           need_arg "$@"; SHELL_BIN_OPT="$2"; shift 2 ;;
        --pack-media)    PACK_MEDIA=1; shift ;;
        --delta-src=*)   DELTA_SRC_OPT="${1#*=}"; [ -n "$DELTA_SRC_OPT" ] || die "--delta-src requires a value"; shift ;;
        --delta-src)     need_arg "$@"; DELTA_SRC_OPT="$2"; shift 2 ;;
        --media-raw=*)   MEDIA_RAW_BIN_OPT="${1#*=}"; [ -n "$MEDIA_RAW_BIN_OPT" ] || die "--media-raw requires a value"; shift ;;
        --media-raw)     need_arg "$@"; MEDIA_RAW_BIN_OPT="$2"; shift 2 ;;
        --no-delta)      NO_DELTA=1; shift ;;
        --media-pack=*)  MEDIA_PACK_BIN_OPT="${1#*=}"; [ -n "$MEDIA_PACK_BIN_OPT" ] || die "--media-pack requires a value"; shift ;;
        --media-pack)    need_arg "$@"; MEDIA_PACK_BIN_OPT="$2"; shift 2 ;;
        --nsis)          MAKE_NSIS=1; shift ;;
        --makensis=*)    MAKENSIS_OPT="${1#*=}"; [ -n "$MAKENSIS_OPT" ] || die "--makensis requires a value"; shift ;;
        --makensis)      need_arg "$@"; MAKENSIS_OPT="$2"; shift 2 ;;
        --force)         FORCE=1; shift ;;
        --skip-build)    SKIP_BUILD=1; shift ;;
        --dry-run)       DRY_RUN=1; shift ;;
        -h|--help)       usage; exit 0 ;;
        *)               echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

if [ -n "$DELTA_SRC_OPT" ] && [ "$NO_DELTA" -eq 1 ]; then
    die "--delta-src and --no-delta cannot be used together"
fi

if [ -z "$VERSION" ]; then
    VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$REPO/Cargo.toml" \
        | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n1)"
fi
[ -n "$VERSION" ] || die "cannot read [workspace.package] version from Cargo.toml"
validate_version "$VERSION"
if [ -n "${IMOUTO_PACKAGE_ID:-}" ]; then
    [[ "$IMOUTO_PACKAGE_ID" =~ ^imouto/[0-9a-f]{40}/"$VERSION"/[1-9][0-9]*/$ ]] ||
        die "invalid IMOUTO_PACKAGE_ID for version $VERSION"
fi

PYTHON_BIN="$(find_python)" || die "Python 3 was not found; set PYTHON_BIN."
"$PYTHON_BIN" -I -B -S -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)' || \
    die "Python 3.8 or newer is required: $PYTHON_BIN"

DATA_ROOT="$(abs_path "$DATA_ROOT")"
[ -d "$DATA_ROOT/BasicData" ] || die "data root has no BasicData directory: $DATA_ROOT"
[ -f "$MANIFEST" ] || die "release manifest not found: $MANIFEST"
[ -f "$RELEASE_DATA_TOOL" ] || die "release data helper not found: $RELEASE_DATA_TOOL"
DELTA_MEDIA_TOOL="$(abs_path "$DELTA_MEDIA_TOOL")"
[ -f "$DELTA_MEDIA_TOOL" ] || die "delta media helper not found: $DELTA_MEDIA_TOOL"

if [ -n "$DELTA_SRC_OPT" ]; then
    DELTA_SRC="$(abs_path "$DELTA_SRC_OPT")"
    [ -d "$DELTA_SRC" ] || die "delta media staging tree missing: $DELTA_SRC"
    [ "$(basename "$DELTA_SRC")" = "media-src" ] || \
        die "delta media staging tree must be named media-src: $DELTA_SRC"
fi

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$REPO/dist/$VERSION/windows"
fi
OUT_DIR="$(abs_path "$OUT_DIR")"

PACKAGE_NAME="ImoutoLife-$VERSION-shell-windows-amd64"
STAGE_DIR="$OUT_DIR/$PACKAGE_NAME"
ZIP_NAME="$PACKAGE_NAME.zip"
ZIP_PATH="$OUT_DIR/$ZIP_NAME"
SETUP_NAME="$PACKAGE_NAME-setup.exe"
SETUP_PATH="$OUT_DIR/$SETUP_NAME"
SUMS_PATH="$OUT_DIR/SHA256SUMS.txt"
if [ -n "$SHELL_BIN_OPT" ]; then
    SHELL_BIN="$(abs_path "$SHELL_BIN_OPT")"
else
    SHELL_BIN="$REPO/target/release-dist/wolf-shell.exe"
fi

if [ "$MAKE_NSIS" -eq 1 ]; then
    [ -f "$NSIS_RENDERER" ] || die "NSIS renderer not found: $NSIS_RENDERER"
    [ -f "$SETUP_ICON" ] || die "NSIS setup icon not found: $SETUP_ICON"
fi

SYSTEM_SAVE=""
SYSTEM_SAVE_SOURCE=""
if [ -n "$SYSTEM_SAVE_OPT" ]; then
    SYSTEM_SAVE="$(abs_path "$SYSTEM_SAVE_OPT")"
    SYSTEM_SAVE_SOURCE="--system-save"
elif [ -f "$REPO/work/out/retail_saves/System.sav" ]; then
    SYSTEM_SAVE="$REPO/work/out/retail_saves/System.sav"
    SYSTEM_SAVE_SOURCE="work/out/retail_saves/System.sav"
elif [ -f "$DATA_ROOT/Save/System.sav" ]; then
    SYSTEM_SAVE="$DATA_ROOT/Save/System.sav"
    SYSTEM_SAVE_SOURCE="$DATA_ROOT/Save/System.sav (fallback)"
    echo "warning: retail System.sav template not found at work/out/retail_saves/System.sav" >&2
    echo "warning: falling back to $SYSTEM_SAVE" >&2
else
    die "no clean System.sav template found (checked work/out/retail_saves/System.sav and $DATA_ROOT/Save/System.sav)"
fi
[ -s "$SYSTEM_SAVE" ] || die "System.sav template is empty: $SYSTEM_SAVE"
[ "$(basename "$SYSTEM_SAVE" | tr '[:upper:]' '[:lower:]')" = "system.sav" ] || \
    die "System.sav template must be named System.sav: $SYSTEM_SAVE"

verify_retail_system "$SYSTEM_SAVE"

DATA_MODE="unpacked-manifest"
if [ -f "$DATA_ROOT/media.pak" ]; then
    DATA_MODE="media-pak"
elif [ "$PACK_MEDIA" -eq 1 ]; then
    DATA_MODE="pack-media"
fi

DELTA_MEDIA_ROOT="$REPO/work/out/delta/shell-$VERSION/media-src"
DELTA_REPORT="$REPO/work/out/delta/shell-$VERSION/delta-report.json"
DELTA_MODE="n/a"
if [ "$DATA_MODE" = "pack-media" ]; then
    if [ "$NO_DELTA" -eq 1 ]; then
        DELTA_MODE="disabled (--no-delta)"
    elif [ -n "$DELTA_SRC" ]; then
        DELTA_MODE="verify-only ($DELTA_SRC)"
    else
        DELTA_MODE="enabled"
    fi
fi

DOC_FILES=()
for doc in PLAYER_GUIDE.md LICENSE README.md; do
    if [ -f "$REPO/$doc" ]; then
        DOC_FILES+=("$doc")
    fi
done

CARGO_BUILD_ARGS=(build --profile release-dist -p wolf-shell --bin wolf-shell)
if is_windows_host; then
    CARGO_BUILD_ARGS+=(--features windows-subsystem)
fi

TOTAL_STEPS=4
if [ "$MAKE_NSIS" -eq 1 ]; then
    TOTAL_STEPS=5
fi

echo "==> wolf-shell portable packager"
echo "    version     : $VERSION"
echo "    exe         : $SHELL_BIN"
echo "    data-root   : $DATA_ROOT ($DATA_MODE)"
if [ "$DATA_MODE" = "pack-media" ]; then
    echo "    delta-media : $DELTA_MODE"
fi
echo "    system-save : $SYSTEM_SAVE ($SYSTEM_SAVE_SOURCE)"
echo "    out-dir     : $OUT_DIR"
echo "    stage-dir   : $STAGE_DIR"
echo "    zip         : $ZIP_PATH"
if [ "$MAKE_NSIS" -eq 1 ]; then
    echo "    setup-exe   : $SETUP_PATH"
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "==> [dry-run] Step 1/$TOTAL_STEPS: build wolf-shell"
    if [ -n "$SHELL_BIN_OPT" ]; then
        echo "    would reuse: $SHELL_BIN (--exe)"
    elif [ "$SKIP_BUILD" -eq 0 ]; then
        echo "    would run: WOLF_REQUIRE_WIN32_RES=1 IMOUTO_PE_VERSION=$VERSION cargo ${CARGO_BUILD_ARGS[*]}"
    else
        echo "    would reuse: $SHELL_BIN (--skip-build)"
    fi
    echo "    would verify executable: $SHELL_BIN"

    echo "==> [dry-run] Step 2/$TOTAL_STEPS: stage portable layout in $STAGE_DIR"
    echo "    would copy: $SHELL_BIN -> $STAGE_DIR/Imouto Life.exe"
    if is_windows_host && [ -f "$INTEGRITY_FIXER" ]; then
        echo "    would normalize Windows integrity: $STAGE_DIR/Imouto Life.exe"
    fi
    if [ "$DATA_MODE" = "media-pak" ] || [ "$DATA_MODE" = "pack-media" ]; then
        if [ "$DATA_MODE" = "pack-media" ]; then
            if [ "$NO_DELTA" -eq 1 ]; then
                echo "    delta mode  : $DELTA_MODE"
                echo "    would pack raw media directly from: $DATA_ROOT"
            else
                echo "    delta mode  : $DELTA_MODE"
                if [ -n "$DELTA_SRC" ]; then
                    echo "    would verify lossless delta media via: $DELTA_MEDIA_TOOL (--verify-only)"
                    echo "    delta dir   : $DELTA_SRC"
                else
                    echo "    would stage lossless delta media via: $DELTA_MEDIA_TOOL"
                    echo "    delta dir   : $DELTA_MEDIA_ROOT"
                    echo "    delta report: $DELTA_REPORT"
                fi
                if MEDIA_RAW_TOOL="$(find_media_raw_bin)"; then
                    if [ -z "$MEDIA_RAW_BIN_OPT" ] && [ -z "${MEDIA_RAW_BIN:-}" ] && [ "$SKIP_BUILD" -eq 0 ] && [ -z "$SHELL_BIN_OPT" ]; then
                        echo "    would build: cargo build -q -p wolf-game --bin media-raw"
                    fi
                    echo "    media-raw   : $MEDIA_RAW_TOOL"
                elif [ -n "$MEDIA_RAW_BIN_OPT" ]; then
                    echo "warning: a real --pack-media run would stop because --media-raw was not found or not executable: $MEDIA_RAW_BIN_OPT" >&2
                elif [ -n "${MEDIA_RAW_BIN:-}" ]; then
                    echo "warning: a real --pack-media run would stop because MEDIA_RAW_BIN was not found or not executable: $MEDIA_RAW_BIN" >&2
                else
                    echo "    would build: cargo build -q -p wolf-game --bin media-raw"
                    echo "    media-raw   : $REPO/target/debug/media-raw"
                fi
                DELTA_DRY_ARGS=(
                    "$(py_path "$DELTA_MEDIA_TOOL")"
                    --root "$(py_path "$DATA_ROOT")"
                    --manifest "$(py_path "$MANIFEST")"
                    --dest "$(py_path "${DELTA_SRC:-$DELTA_MEDIA_ROOT}")"
                    --dry-run
                )
                if [ -n "$DELTA_SRC" ]; then
                    DELTA_DRY_ARGS+=(--verify-only)
                fi
                for prefix in "${MEDIA_PREFIXES[@]}"; do
                    DELTA_DRY_ARGS+=(--include-prefix "$prefix")
                done
                "$PYTHON_BIN" "${DELTA_DRY_ARGS[@]}"
            fi
            if MEDIA_PACK_TOOL="$(find_media_pack_bin)"; then
                echo "    would pack temporary media.pak via: $MEDIA_PACK_TOOL"
            elif [ -n "$MEDIA_PACK_BIN_OPT" ]; then
                echo "warning: a real --pack-media run would stop because --media-pack was not found: $MEDIA_PACK_BIN_OPT" >&2
            elif [ -n "${MEDIA_PACK_BIN:-}" ]; then
                echo "warning: a real --pack-media run would stop because MEDIA_PACK_BIN was not found or not executable: $MEDIA_PACK_BIN" >&2
            else
                echo "    would build: cargo build --profile release-dist -p wolf-format --bin media-pack"
                echo "    would pack temporary media.pak via: target/release-dist/media-pack"
            fi
            if [ "$NO_DELTA" -eq 1 ]; then
                echo "    would pack media.pak from: $DATA_ROOT"
            else
                echo "    would pack media.pak from: ${DELTA_SRC:-$DELTA_MEDIA_ROOT}"
            fi
            echo "    would include prefixes: ${MEDIA_PREFIXES[*]}"
        fi
        PLAN_ARGS=(
            "$(py_path "$RELEASE_DATA_TOOL")" plan
            --root "$(py_path "$DATA_ROOT")"
            --manifest "$(py_path "$MANIFEST")"
            --system-save "$(py_path "$SYSTEM_SAVE")"
        )
        for prefix in "${MEDIA_PREFIXES[@]}"; do
            PLAN_ARGS+=(--exclude-prefix "$prefix")
        done
        if [ "$DATA_MODE" = "pack-media" ]; then
            echo "    would stage Data/ via release_data.py stage-ios (temporary media.pak + plaintext allowlist + System.sav)"
        else
            echo "    would stage Data/ via release_data.py stage-ios (media.pak + plaintext allowlist + System.sav)"
        fi
    else
        PLAN_ARGS=(
            "$(py_path "$RELEASE_DATA_TOOL")" plan
            --root "$(py_path "$DATA_ROOT")"
            --manifest "$(py_path "$MANIFEST")"
            --system-save "$(py_path "$SYSTEM_SAVE")"
        )
        echo "    would stage Data/ via release_data.py stage (release allowlist + System.sav)"
    fi
    "$PYTHON_BIN" "${PLAN_ARGS[@]}"
    if [ "${#DOC_FILES[@]}" -gt 0 ]; then
        echo "    would copy docs: ${DOC_FILES[*]}"
    fi

    echo "==> [dry-run] Step 3/$TOTAL_STEPS: compress zip via Python zipfile"
    echo "    would create: $ZIP_PATH"

    if [ "$MAKE_NSIS" -eq 1 ]; then
        echo "==> [dry-run] Step 4/$TOTAL_STEPS: build NSIS installer"
        if check_makensis; then
            echo "    would render: $REPO/work/out/nsis/ImoutoLife-$VERSION-shell.nsi"
            echo "    would create: $SETUP_PATH"
            if is_windows_host && [ -f "$INTEGRITY_FIXER" ]; then
                echo "    would normalize Windows integrity: $SETUP_PATH"
            fi
        else
            echo "warning: a real --nsis run would stop because makensis was not found" >&2
        fi
    fi

    echo "==> [dry-run] Step $TOTAL_STEPS/$TOTAL_STEPS: generate SHA256SUMS.txt and run release_audit.py"
    echo "    would write : $SUMS_PATH (LF, double-space SHA-256)"
    echo "    would hash  : $ZIP_NAME"
    if [ "$MAKE_NSIS" -eq 1 ]; then
        echo "    would hash  : $SETUP_NAME"
    fi
    if [ -f "$RELEASE_AUDIT_TOOL" ]; then
        echo "    would run   : $PYTHON_BIN tools/release_audit.py --platform windows-archive --dist $OUT_DIR"
    fi
    exit 0
fi

if [ "$MAKE_NSIS" -eq 1 ]; then
    check_makensis || exit 1
fi

if [ -L "$STAGE_DIR" ]; then
    die "refusing to use symbolic link as staging directory: $STAGE_DIR"
fi
if [ -e "$STAGE_DIR" ]; then
    "$PYTHON_BIN" -I -B -S - "$(py_path "$STAGE_DIR")" <<'PY'
import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path("tools/package").resolve()))
from build_manifest import RETAIL_SYSTEM, hash_file

root = Path(sys.argv[1]).resolve()
savedata_re = re.compile(r"^savedata.*\.sav(?:\..*)?$", re.IGNORECASE)
found: list[str] = []
for dirpath, dirnames, filenames in os.walk(root):
    dirnames.sort()
    for name in sorted(filenames):
        path = Path(dirpath) / name
        lower = name.casefold()
        reason = None
        if savedata_re.match(name) or lower == "_bg_resume.sav" or lower.endswith(".prev") or ".sav." in lower:
            reason = "player save or backup"
        elif lower == "system.sav":
            try:
                if hash_file(path) != RETAIL_SYSTEM:
                    reason = "non-retail System.sav"
            except OSError:
                reason = "unreadable System.sav"
        elif lower.endswith(".sav"):
            reason = "player save"
        if reason:
            found.append(f"{path.relative_to(root).as_posix()} ({reason})")

if found:
    print("error: refusing to delete staging directory containing player saves or backups:", file=sys.stderr)
    for item in found:
        print(f"  {item}", file=sys.stderr)
    print(f"back up or move these files before packaging: {root}", file=sys.stderr)
    raise SystemExit(1)
PY
    if [ "$FORCE" -ne 1 ]; then
        die "staging directory already exists (pass --force to replace): $STAGE_DIR"
    fi
fi

# Step 1: Build single-executable wolf-shell binary.
if [ -n "$SHELL_BIN_OPT" ]; then
    echo "==> Step 1/$TOTAL_STEPS: using custom executable (--exe): $SHELL_BIN"
elif [ "$SKIP_BUILD" -eq 0 ]; then
    echo "==> Step 1/$TOTAL_STEPS: cargo ${CARGO_BUILD_ARGS[*]}"
    if [ -f "$REPO/tools/env.sh" ]; then
        # shellcheck source=/dev/null
        source "$REPO/tools/env.sh" >/dev/null
    fi
    WOLF_REQUIRE_WIN32_RES=1 IMOUTO_PE_VERSION="$VERSION" cargo "${CARGO_BUILD_ARGS[@]}"
else
    echo "==> Step 1/$TOTAL_STEPS: skipping build (--skip-build)"
fi
[ -f "$SHELL_BIN" ] || die "built binary missing: $SHELL_BIN (run without --skip-build or pass --exe PATH)"

# Step 2: Stage output folder with Imouto Life.exe, clean Data/, and docs.
echo "==> Step 2/$TOTAL_STEPS: staging $STAGE_DIR"
require_under_work_out "staging" "$STAGE_DIR"
mkdir -p "$OUT_DIR"
if [ -e "$STAGE_DIR" ] || [ -L "$STAGE_DIR" ]; then
    safe_rm_rf "$STAGE_DIR"
fi
mkdir -p "$STAGE_DIR"

cp -- "$SHELL_BIN" "$STAGE_DIR/Imouto Life.exe"
normalize_exe_integrity "$STAGE_DIR/Imouto Life.exe"

if [ "$DATA_MODE" = "media-pak" ]; then
    "$PYTHON_BIN" "$(py_path "$RELEASE_DATA_TOOL")" stage-ios \
        --root "$(py_path "$DATA_ROOT")" \
        --manifest "$(py_path "$MANIFEST")" \
        --dest "$(py_path "$STAGE_DIR/Data")" \
        --system-save "$(py_path "$SYSTEM_SAVE")" \
        --media-pak "$(py_path "$DATA_ROOT/media.pak")"
elif [ "$DATA_MODE" = "pack-media" ]; then
    if [ -n "$MEDIA_PACK_BIN_OPT" ]; then
        MEDIA_PACK_TOOL="$(find_media_pack_bin)" || \
            die "--media-pack binary not found or not executable: $MEDIA_PACK_BIN_OPT"
    elif [ -n "${MEDIA_PACK_BIN:-}" ]; then
        MEDIA_PACK_TOOL="$(find_media_pack_bin)" || \
            die "MEDIA_PACK_BIN binary not found or not executable: $MEDIA_PACK_BIN"
    elif ! MEDIA_PACK_TOOL="$(find_media_pack_bin)"; then
        echo "    building media-pack (release-dist)"
        if [ -f "$REPO/tools/env.sh" ]; then
            # shellcheck source=/dev/null
            source "$REPO/tools/env.sh" >/dev/null
        fi
        cargo build --profile release-dist -p wolf-format --bin media-pack
        MEDIA_PACK_TOOL="$(find_media_pack_bin)" || \
            die "media-pack binary missing after cargo build"
    fi

    PACK_SOURCE_ROOT="$DATA_ROOT"
    if [ "$NO_DELTA" -eq 0 ]; then
        if [ -n "$MEDIA_RAW_BIN_OPT" ]; then
            MEDIA_RAW_TOOL="$(find_media_raw_bin)" || \
                die "--media-raw binary not found or not executable: $MEDIA_RAW_BIN_OPT"
        elif [ -n "${MEDIA_RAW_BIN:-}" ]; then
            MEDIA_RAW_TOOL="$(find_media_raw_bin)" || \
                die "MEDIA_RAW_BIN binary not found or not executable: $MEDIA_RAW_BIN"
        elif { [ "$SKIP_BUILD" -eq 0 ] && [ -z "$SHELL_BIN_OPT" ]; } || ! MEDIA_RAW_TOOL="$(find_media_raw_bin)"; then
            echo "    building media-raw (debug)"
            if [ -f "$REPO/tools/env.sh" ]; then
                # shellcheck source=/dev/null
                source "$REPO/tools/env.sh" >/dev/null
            fi
            cargo build -q -p wolf-game --bin media-raw
            MEDIA_RAW_TOOL="$(find_media_raw_bin)" || \
                die "media-raw binary missing after cargo build"
        fi

        DELTA_ARGS=(
            --root "$(py_path "$DATA_ROOT")"
            --manifest "$(py_path "$MANIFEST")"
        )
        for prefix in "${MEDIA_PREFIXES[@]}"; do
            DELTA_ARGS+=(--include-prefix "$prefix")
        done
        DELTA_ARGS+=(--raw-decoder "$(py_path "$MEDIA_RAW_TOOL")")
        if [ -n "$DELTA_SRC" ]; then
            echo "    verifying existing lossless delta media tree: $DELTA_SRC"
            DELTA_ARGS+=(
                --dest "$(py_path "$DELTA_SRC")"
                --verify-only
            )
            PACK_SOURCE_ROOT="$DELTA_SRC"
        else
            mkdir -p "$(dirname "$DELTA_REPORT")"
            echo "    staging lossless VP8L + WOLFDLT1 Modes 1-3 media: $DELTA_MEDIA_ROOT"
            DELTA_ARGS+=(
                --dest "$(py_path "$DELTA_MEDIA_ROOT")"
                --report-json "$(py_path "$DELTA_REPORT")"
            )
            PACK_SOURCE_ROOT="$DELTA_MEDIA_ROOT"
        fi
        "$PYTHON_BIN" "$(py_path "$DELTA_MEDIA_TOOL")" "${DELTA_ARGS[@]}"
        [ -d "$PACK_SOURCE_ROOT" ] || \
            die "lossless delta media staging tree missing: $PACK_SOURCE_ROOT"
    else
        echo "    lossless delta media skipped (--no-delta); packing raw media from $DATA_ROOT"
    fi

    mkdir -p "$REPO/work/out"
    TMP_MEDIA_DIR="$(mktemp -d "$REPO/work/out/package-shell-media.XXXXXX")"
    TMP_MEDIA_PAK="$TMP_MEDIA_DIR/media.pak"
    PACK_ARGS=(
        --root "$(py_path "$PACK_SOURCE_ROOT")"
        --manifest "$(py_path "$MANIFEST")"
        --output "$(py_path "$TMP_MEDIA_PAK")"
        --compression auto
        --zstd-level 9
    )
    for prefix in "${MEDIA_PREFIXES[@]}"; do
        PACK_ARGS+=(--include-prefix "$prefix")
    done
    echo "    packing media prefixes from $PACK_SOURCE_ROOT via $MEDIA_PACK_TOOL -> $TMP_MEDIA_PAK"
    "$MEDIA_PACK_TOOL" "${PACK_ARGS[@]}"
    [ -s "$TMP_MEDIA_PAK" ] || die "media-pack produced an empty archive: $TMP_MEDIA_PAK"
    "$PYTHON_BIN" "$(py_path "$RELEASE_DATA_TOOL")" stage-ios \
        --root "$(py_path "$DATA_ROOT")" \
        --manifest "$(py_path "$MANIFEST")" \
        --dest "$(py_path "$STAGE_DIR/Data")" \
        --system-save "$(py_path "$SYSTEM_SAVE")" \
        --media-pak "$(py_path "$TMP_MEDIA_PAK")"
else
    "$PYTHON_BIN" "$(py_path "$RELEASE_DATA_TOOL")" stage \
        --root "$(py_path "$DATA_ROOT")" \
        --manifest "$(py_path "$MANIFEST")" \
        --dest "$(py_path "$STAGE_DIR/Data")" \
        --system-save "$(py_path "$SYSTEM_SAVE")"
fi

# Defensive verification: zero numbered saves anywhere in staged Data/, exact System.sav in Data/Save/.
"$PYTHON_BIN" - "$(py_path "$STAGE_DIR/Data")" <<'PY'
import os
import re
import sys
from pathlib import Path

data_dir = Path(sys.argv[1]).resolve()
savedata_re = re.compile(r"^savedata.*\.sav$", re.IGNORECASE)

unexpected_saves: list[str] = []
for root, dirnames, filenames in os.walk(data_dir):
    dirnames.sort()
    for fname in sorted(filenames):
        if savedata_re.match(fname):
            rel = (Path(root) / fname).relative_to(data_dir).as_posix()
            unexpected_saves.append(rel)

if unexpected_saves:
    print("unexpected SaveData*.sav in staged package:", file=sys.stderr)
    for rel in unexpected_saves:
        print(rel, file=sys.stderr)
    raise SystemExit(1)

save_dir = data_dir / "Save"
system_sav = save_dir / "System.sav"
if not system_sav.is_file() or system_sav.stat().st_size <= 0:
    print("error: staged package is missing non-empty Data/Save/System.sav", file=sys.stderr)
    raise SystemExit(1)

save_entries = sorted(p.name for p in save_dir.iterdir())
if save_entries != ["System.sav"]:
    print("Data/Save/ must contain only System.sav, found:", file=sys.stderr)
    for name in save_entries:
        print(name, file=sys.stderr)
    raise SystemExit(1)
PY

verify_retail_system "$STAGE_DIR/Data/Save/System.sav"

for doc in "${DOC_FILES[@]}"; do
    cp -- "$REPO/$doc" "$STAGE_DIR/$doc"
done

# Step 3: Compress staged folder into a deterministic portable ZIP via Python zipfile.
echo "==> Step 3/$TOTAL_STEPS: creating $ZIP_PATH"
"$PYTHON_BIN" - "$(py_path "$STAGE_DIR")" "$(py_path "$ZIP_PATH")" <<'PY'
import os
import shutil
import sys
import tempfile
import zipfile
from pathlib import Path

stage_dir = Path(sys.argv[1]).resolve()
zip_path = Path(sys.argv[2]).resolve()
parent_dir = stage_dir.parent
fd, tmp_name = tempfile.mkstemp(
    prefix=f".{zip_path.name}.", suffix=".tmp", dir=zip_path.parent
)
os.close(fd)
tmp_zip = Path(tmp_name)

files = []
for root, dirnames, filenames in os.walk(stage_dir):
    dirnames.sort()
    for name in sorted(filenames):
        full = Path(root) / name
        rel = full.relative_to(parent_dir).as_posix()
        files.append((rel, full))
files.sort(key=lambda item: item[0])

try:
    with zipfile.ZipFile(
        tmp_zip,
        "w",
        compression=zipfile.ZIP_DEFLATED,
        compresslevel=6,
        allowZip64=True,
    ) as zf:
        if os.environ.get("IMOUTO_PACKAGE_ID"):
            zf.comment = os.environ["IMOUTO_PACKAGE_ID"].encode("ascii")
        for rel, full in files:
            info = zipfile.ZipInfo(filename=rel, date_time=(2026, 1, 1, 0, 0, 0))
            is_media_pak = Path(rel).name.lower() == "media.pak"
            info.compress_type = zipfile.ZIP_STORED if is_media_pak else zipfile.ZIP_DEFLATED
            mode = 0o755 if rel.lower().endswith(".exe") else 0o644
            info.external_attr = mode << 16
            with full.open("rb") as rf, zf.open(info, "w") as wf:
                shutil.copyfileobj(rf, wf, 1024 * 1024)

    os.replace(tmp_zip, zip_path)
except BaseException:
    if tmp_zip.exists():
        tmp_zip.unlink()
    raise
print(f"zipped {len(files)} file(s) -> {zip_path} ({zip_path.stat().st_size} bytes)")
PY

HASH_TARGETS=("$(py_path "$ZIP_PATH")")

if [ "$MAKE_NSIS" -eq 1 ]; then
    echo "==> Step 4/$TOTAL_STEPS: building NSIS installer $SETUP_PATH"
    NSIS_BUILD_DIR="$REPO/work/out/nsis"
    NSI_FILE="$NSIS_BUILD_DIR/ImoutoLife-$VERSION-shell.nsi"
    NSIS_TEMP_DIR="$NSIS_BUILD_DIR/temp"
    mkdir -p "$NSIS_BUILD_DIR" "$NSIS_TEMP_DIR"
    TMP_NSI_TEMPLATE="$(mktemp "$NSIS_BUILD_DIR/ImoutoLife-$VERSION-shell.nsi.in.XXXXXX")"
    write_shell_nsis_template "$TMP_NSI_TEMPLATE"
    "$PYTHON_BIN" "$(py_path "$NSIS_RENDERER")" \
        --template "$(py_path "$TMP_NSI_TEMPLATE")" \
        --output "$(py_path "$NSI_FILE")" \
        --source-dir "$(py_path "$STAGE_DIR")" \
        --output-file "$(py_path "$SETUP_PATH")" \
        --setup-icon "$(py_path "$SETUP_ICON")" \
        --version "$VERSION" \
        --app-name "$APP_NAME" \
        --publisher "$APP_PUBLISHER" \
        --copyright "$APP_COPYRIGHT"
    rm -f -- "$TMP_NSI_TEMPLATE"
    TMP_NSI_TEMPLATE=""
    NSI_WIN="$(py_path "$NSI_FILE")"
    NSIS_TEMP_WIN="$(py_path "$NSIS_TEMP_DIR")"
    NSIS_DEFINES=()
    if [ -n "${IMOUTO_PACKAGE_ID:-}" ]; then
        ZIP_HASH="$("$PYTHON_BIN" - "$(py_path "$ZIP_PATH")" <<'PY'
import hashlib
import sys

digest = hashlib.sha256()
with open(sys.argv[1], "rb") as handle:
    for chunk in iter(lambda: handle.read(1024 * 1024), b""):
        digest.update(chunk)
print(digest.hexdigest())
PY
        )"
        NSIS_DEFINES=("/DIMOUTO_PACKAGE_ID=$IMOUTO_PACKAGE_ID" "/DIMOUTO_ZIP_SHA256=$ZIP_HASH")
    fi
    rm -f -- "$SETUP_PATH"
    TEMP="$NSIS_TEMP_WIN" TMP="$NSIS_TEMP_WIN" \
        MSYS2_ARG_CONV_EXCL='*' "$MAKENSIS" /V2 "${NSIS_DEFINES[@]}" "$NSI_WIN"
    [ -f "$SETUP_PATH" ] || die "NSIS did not create: $SETUP_PATH"
    normalize_exe_integrity "$SETUP_PATH"
    HASH_TARGETS+=("$(py_path "$SETUP_PATH")")
fi

# Final step: Write LF double-space SHA256SUMS.txt and audit the output payload.
echo "==> Step $TOTAL_STEPS/$TOTAL_STEPS: writing $SUMS_PATH and auditing payload"
"$PYTHON_BIN" - "$(py_path "$SUMS_PATH")" "${HASH_TARGETS[@]}" <<'PY'
import hashlib
import os
import sys
import tempfile
from pathlib import Path

sums_path = Path(sys.argv[1]).resolve()
artifacts = [Path(arg).resolve() for arg in sys.argv[2:]]

lines = []
for artifact in artifacts:
    digest = hashlib.sha256()
    with artifact.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    lines.append(f"{digest.hexdigest()}  {artifact.name}\n")

fd, tmp_name = tempfile.mkstemp(
    prefix=f".{sums_path.name}.", suffix=".tmp", dir=sums_path.parent
)
tmp_sums = Path(tmp_name)
try:
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
        handle.writelines(lines)
    os.replace(tmp_sums, sums_path)
except BaseException:
    if tmp_sums.exists():
        tmp_sums.unlink()
    raise
for line in lines:
    print(f"sha256: {line.strip()}")
PY

if [ -f "$RELEASE_AUDIT_TOOL" ]; then
    "$PYTHON_BIN" "$(py_path "$RELEASE_AUDIT_TOOL")" \
        --platform windows-archive \
        --dist "$(py_path "$OUT_DIR")"
fi

echo "==> portable shell package ready"
echo "    folder : $STAGE_DIR"
echo "    zip    : $ZIP_PATH"
if [ "$MAKE_NSIS" -eq 1 ]; then
    echo "    setup  : $SETUP_PATH"
fi
echo "    sums   : $SUMS_PATH"
