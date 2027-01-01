# Minimal Linux AppImage Packager (Docker + Actions)

End-to-end packaging from **GitHub Actions -> artifact download -> minimal Docker
AppImage + tar.gz** without installing a full WSL Ubuntu distro or Linux Rust
toolchain.

## Recommended: One-command workflow

Ensure Docker Desktop is running and GitHub credentials are available
(`GH_TOKEN` / `GITHUB_TOKEN`, `gh auth`, or Git Credential Manager), then run
from the repository root:

```bash
bash tools/package-shell-linux-ci.sh --reuse-latest
```

(Or directly on PowerShell: `python tools/package/linux_actions.py --reuse-latest`.)

What it does automatically:
1. Checks clean `HEAD` on Linux build inputs, retail `work/Data/Save/System.sav`,
   and Docker daemon availability.
2. Reuses the latest successful `linux-shell-build` run for `HEAD` (or dispatches
   a new `workflow_dispatch` run on `ubuntu-22.04` / `glibc 2.35` and waits).
3. Downloads `ImoutoLife-<ver>-shell-linux-x86_64-bin` (using local RayBurst if
   configured, with built-in HTTP fallback) and verifies artifact SHA-256.
4. Verifies `wolf-shell` + `build.json` against `SHA256SUMS.txt` and `HEAD`.
5. Builds the ~150 MB `imouto-linux-packager` Docker image if not yet built.
6. Runs the container with read-only mounts to produce and audit
   `ImoutoLife-<ver>-shell-linux-x86_64.{AppImage,tar.gz}`, `package.json`, and
   `SHA256SUMS.txt` under `work/out/dist/linux-shell/<git_sha>/<version>/`.
7. Verifies all four output files against `SHA256SUMS.txt`.

Useful flags:
- `--dry-run`: validate local inputs and print the plan without calling GitHub or Docker.
- `--run-id <id>`: download from a specific `linux-shell-build` run.
- `--bin-dir <dir>`: skip Actions and package an already-downloaded `wolf-shell` + `build.json`.
- `--skip-docker`: only fetch and verify the Actions binary.
- `--rebuild-image`: rebuild `imouto-linux-packager`.

## Manual Docker steps (fallback)

```powershell
docker build -t imouto-linux-packager tools/package/linux-packager
docker run --rm `
  -v "${PWD}:/src:ro" `
  -v "${PWD}\work\Data:/data:ro" `
  -v "${PWD}\work\out\linux-bin:/bin-in:ro" `
  -v "${PWD}\work\out\dist\linux-shell:/out" `
  imouto-linux-packager
```

No game data is uploaded to CI or baked into the Docker image.
