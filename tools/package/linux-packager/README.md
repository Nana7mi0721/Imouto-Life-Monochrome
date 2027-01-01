# Minimal Linux AppImage Packager (Docker)

Packages a GitHub Actions-built `wolf-shell` (`release-dist`) together with local
`work/Data` into verified `ImoutoLife-<ver>-shell-linux-x86_64.{AppImage,tar.gz}`,
`package.json`, and `SHA256SUMS.txt` without installing a full WSL Ubuntu distro or
Linux Rust toolchain.

## 1. Build the Linux binary in GitHub Actions

Trigger the **`linux-shell-build`** workflow (`workflow_dispatch`, runs on
`ubuntu-22.04` / `glibc 2.35`), then download the artifact
`ImoutoLife-<ver>-shell-linux-x86_64-bin` and extract `wolf-shell` and
`build.json` into `work/out/linux-bin/` (gitignored).

## 2. Build the ~150 MB packager image (once)

Start Docker Desktop, then from the repository root (PowerShell):

```powershell
docker build -t imouto-linux-packager tools/package/linux-packager
```

To pin tool hashes, pass `--build-arg APPIMAGETOOL_SHA256=<hex> --build-arg RUNTIME_SHA256=<hex>`.

## 3. Package AppImage + tar.gz locally

```powershell
docker run --rm `
  -v "${PWD}:/src:ro" `
  -v "${PWD}\work\Data:/data:ro" `
  -v "${PWD}\work\out\linux-bin:/bin-in:ro" `
  -v "${PWD}\work\out\dist\linux-shell:/out" `
  imouto-linux-packager
```

Outputs are written to `work/out/dist/linux-shell/<git_sha>/<version>/` and
checked against `SHA256SUMS.txt` before exit. No game data is uploaded to CI or
baked into the Docker image.
