#!/usr/bin/env bash
set -euo pipefail

src_dir="${SRC_DIR:-/src}"
data_dir="${DATA_DIR:-/data}"
bin_dir="${BIN_DIR:-/bin-in}"
out_dir="${OUT_DIR:-/out}"
work_repo="/tmp/imouto-repo"

for req in "$src_dir/.git" "$data_dir/BasicData/CommonEvent.dat" "$bin_dir/wolf-shell" "$bin_dir/build.json"; do
  if [[ ! -e "$req" ]]; then
    echo "error: missing required mount input: $req" >&2
    exit 1
  fi
done

if [[ ! -f "${APPIMAGETOOL:-}" || -L "${APPIMAGETOOL:-}" || ! -x "${APPIMAGETOOL:-}" ]]; then
  echo "error: APPIMAGETOOL must be a non-symlink executable file" >&2
  exit 1
fi
if [[ ! -f "${APPIMAGETOOL_RUNTIME_FILE:-}" || -L "${APPIMAGETOOL_RUNTIME_FILE:-}" ]]; then
  echo "error: APPIMAGETOOL_RUNTIME_FILE must be a non-symlink regular file" >&2
  exit 1
fi

git config --global --add safe.directory "$src_dir"
rm -rf "$work_repo"
git clone --no-hardlinks --local "$src_dir" "$work_repo"

read -r build_sha build_version < <(python3 -c '
import json, pathlib, re, sys
rec = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
sha = rec["git_sha"]
ver = rec["version"]
if not re.fullmatch(r"[0-9a-f]{40}", sha):
    raise SystemExit("invalid git_sha in build.json")
if not re.fullmatch(r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}(?:-rc[1-9][0-9]{0,4})?", ver):
    raise SystemExit("invalid version in build.json")
print(sha, ver)
' "$bin_dir/build.json")

head_sha="$(git -C "$work_repo" rev-parse --verify HEAD)"
if [[ "$head_sha" != "$build_sha" ]]; then
  echo "error: repo HEAD ($head_sha) does not match build.json git_sha ($build_sha)" >&2
  exit 1
fi

bin_stage="$work_repo/work/out/linux-shell/$build_sha/$build_version"
mkdir -p "$bin_stage"
cp "$bin_dir/wolf-shell" "$bin_stage/wolf-shell"
cp "$bin_dir/build.json" "$bin_stage/build.json"
chmod 0755 "$bin_stage/wolf-shell"
chmod 0644 "$bin_stage/build.json"

cd "$work_repo"
bash tools/package-shell-linux.sh \
  --version "$build_version" \
  --data-root "$data_dir" \
  --bin "$bin_stage/wolf-shell" \
  --appimagetool "$APPIMAGETOOL" \
  --runtime-file "$APPIMAGETOOL_RUNTIME_FILE"

dist_src="$work_repo/work/out/dist/linux-shell/$build_sha/$build_version"
dist_dst="$out_dir/$build_sha/$build_version"
mkdir -p "$dist_dst"
cp -f "$dist_src"/* "$dist_dst/"
chmod 0644 "$dist_dst/package.json" "$dist_dst/SHA256SUMS.txt" "$dist_dst/"*.tar.gz
chmod 0755 "$dist_dst/"*.AppImage
(cd "$dist_dst" && sha256sum -c SHA256SUMS.txt)
ls -lh "$dist_dst"
