# Packaging

Artifacts for distributing Corvid on Linux. Two binaries are produced from this
workspace: `corvid` (the headless proxy + API/CLI) and `corvid-desktop` (the
native gpui app, which embeds the same backend).

| File | Purpose |
|------|---------|
| `corvid-desktop.desktop` | Freedesktop application entry (menus, `StartupWMClass=corvid`) |
| `corvid.svg` | Scalable icon (original artwork; installs to `hicolor/scalable/apps`) |
| `PKGBUILD` | Arch Linux / AUR recipe building both binaries from source |
| `build-appimage.sh` | Builds a portable `.AppImage` of the desktop app via `linuxdeploy` |

## Arch Linux (AUR)

```sh
# from a checkout of the repo (the PKGBUILD builds in place via $startdir):
makepkg -si
```

For a published AUR package, set `source=(...)` to the tagged release tarball and fill in
`sha256sums`, then drop the `cd "$startdir"` lines in favour of the extracted `$srcdir`.

## AppImage

```sh
./packaging/build-appimage.sh        # needs linuxdeploy on PATH
```

Produces `corvid-<version>-x86_64.AppImage` in the repo root. The image bundles both
binaries, so `./corvid-*.AppImage` launches the desktop app and the headless proxy is
available inside the image at `usr/bin/corvid`.

## Manual install

```sh
(cd web && npm ci && npm run build)
cargo build --release -p corvid-cli -p corvid-desktop
sudo install -Dm755 target/release/corvid         /usr/bin/corvid
sudo install -Dm755 target/release/corvid-desktop /usr/bin/corvid-desktop
sudo install -Dm644 packaging/corvid-desktop.desktop /usr/share/applications/corvid-desktop.desktop
sudo install -Dm644 packaging/corvid.svg /usr/share/icons/hicolor/scalable/apps/corvid.svg
```
