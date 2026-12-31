#!/usr/bin/env bash
# Source this in git-bash:  source tools/env.sh
# NOTE: use msys paths (/c/..., /e/...). Windows-style paths (C:/...) DO NOT work in git-bash PATH.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd)"
if [ -n "$SCRIPT_DIR" ] && [ -d "$SCRIPT_DIR" ]; then
    T="$SCRIPT_DIR"
    export IMO="$(cd "$SCRIPT_DIR/.." >/dev/null 2>&1 && pwd)"
else
    T="$(pwd)/tools"
    export IMO="$(pwd)"
fi
export PATH="$T/bin:$T/cmake/bin:$T/ffmpeg/bin:${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
export RUSTUP_DIST_SERVER="${RUSTUP_DIST_SERVER:-https://mirrors.ustc.edu.cn/rust-static}"
export RUSTUP_UPDATE_ROOT="${RUSTUP_UPDATE_ROOT:-https://mirrors.ustc.edu.cn/rust-static/rustup}"
export CARGO_NET_GIT_FETCH_WITH_CLI=true
# Optional static RE toolchain for the original Game.exe. Override GHIDRA_HOME and
# GHIDRA_JAVA_HOME when the tools are installed outside the default locations.
# Always drive Ghidra through tools/re/ghidra/run_ghidra.sh (it calls analyzeHeadless.bat via
# cmd.exe): the msys support/analyzeHeadless cannot probe JAVA_HOME correctly under Git-Bash.
export GHIDRA_HOME="${GHIDRA_HOME:-${GHIDRA_INSTALL_DIR:-$HOME/ghidra_12.2_PUBLIC}}"
export GHIDRA_INSTALL_DIR="$GHIDRA_HOME"
export GHIDRA_JAVA_HOME="${GHIDRA_JAVA_HOME:-${JAVA_HOME:-}}"
export JAVA21_HOME="${JAVA21_HOME:-${JAVA_HOME:-}}"
# Optional HarmonyOS NEXT toolchain environment. Respect caller-provided values
# without inventing defaults or failing when SDK / DevEco Studio are not installed.
_wolf_to_msys() {
    if command -v cygpath >/dev/null 2>&1; then
        cygpath -u "$1" 2>/dev/null || printf '%s\n' "$1"
    else
        printf '%s\n' "$1"
    fi
}
_wolf_append_path() {
    if [ -n "$1" ] && [ -d "$1" ]; then
        case ":$PATH:" in
            *":$1:"*) ;;
            *) PATH="$PATH:$1" ;;
        esac
    fi
}
for _wolf_var in DEVECO_HOME DEVECO_SDK_HOME OHOS_SDK_HOME HVIGOR_HOME; do
    if [ -n "${!_wolf_var:-}" ]; then
        export "$_wolf_var"
    fi
done
if [ -n "${DEVECO_HOME:-}" ]; then
    _wolf_dir="$(_wolf_to_msys "$DEVECO_HOME")"
    _wolf_append_path "$_wolf_dir/tools/hvigor/bin"
    _wolf_append_path "$_wolf_dir/sdk/default/openharmony/toolchains"
fi
if [ -n "${HVIGOR_HOME:-}" ]; then
    _wolf_dir="$(_wolf_to_msys "$HVIGOR_HOME")"
    _wolf_append_path "$_wolf_dir/bin"
    _wolf_append_path "$(dirname "$_wolf_dir")/tool/node"
    _wolf_append_path "$(dirname "$_wolf_dir")/ohpm/bin"
fi
if [ -n "${DEVECO_SDK_HOME:-}" ]; then
    _wolf_dir="$(_wolf_to_msys "$DEVECO_SDK_HOME")"
    _wolf_append_path "$_wolf_dir/default/openharmony/toolchains"
    _wolf_append_path "$_wolf_dir/openharmony/toolchains"
fi
if [ -n "${OHOS_SDK_HOME:-}" ]; then
    _wolf_dir="$(_wolf_to_msys "$OHOS_SDK_HOME")"
    _wolf_append_path "$_wolf_dir/default/openharmony/toolchains"
    _wolf_append_path "$_wolf_dir/openharmony/toolchains"
    _wolf_append_path "$_wolf_dir/toolchains"
fi
export PATH
unset -f _wolf_to_msys _wolf_append_path
unset _wolf_var _wolf_dir
echo "[env] rustc $(rustc --version 2>/dev/null | cut -d' ' -f2) | rg $(rg --version 2>/dev/null | head -1 | cut -d' ' -f2)"
