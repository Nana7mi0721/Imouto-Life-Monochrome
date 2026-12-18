# Shared lookup for locally built aggressive Godot export templates.

aggressive_template_relpath() {
    case "$1" in
        windows) printf '%s\n' "windows/godot_windows_template_release_x86_64.exe" ;;
        android) printf '%s\n' "android/android_release.apk" ;;
        ios) printf '%s\n' "ios/ios.zip" ;;
        *) return 2 ;;
    esac
}

find_latest_aggressive_template() {
    local root="$1"
    local kind="$2"
    local rel candidate
    local nullglob_was_set=0
    local candidates=()

    rel="$(aggressive_template_relpath "$kind")" || return 2
    shopt -q nullglob && nullglob_was_set=1
    shopt -s nullglob
    for candidate in "$root"/work/out/godot-template/out/*-aggressive/"$rel"; do
        if [ -s "$candidate" ]; then
            candidates+=("$candidate")
        fi
    done
    if [ "$nullglob_was_set" -eq 0 ]; then
        shopt -u nullglob
    fi
    [ "${#candidates[@]}" -gt 0 ] || return 1

    if printf '1.10\n1.9\n' | LC_ALL=C sort -V >/dev/null 2>&1; then
        printf '%s\n' "${candidates[@]}" | LC_ALL=C sort -V | tail -n 1
    else
        printf '%s\n' "${candidates[@]}" | LC_ALL=C sort | tail -n 1
    fi
}
