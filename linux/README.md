# BookReader on Linux

Linux builds are produced with Tauri's Linux bundlers from the same
frontend (`src/`) and Rust backend (`src-tauri/`) as Windows/macOS/Android.

## Install

- **AppImage** (any distro): download `BookReader-linux-x86_64.AppImage`,
  `chmod +x` it, and run it. Needs FUSE (or `--appimage-extract-and-run`).
- **Debian/Ubuntu**: install the `.deb` (`sudo apt install ./bookreader_*.deb`);
  it pulls in `libwebkit2gtk-4.1-0`, GTK 3, ALSA, and D-Bus libraries.
- **Fedora**: install the `.rpm` (`sudo dnf install ./BookReader-*.rpm`);
  it pulls in `webkit2gtk4.1`, GTK 3, ALSA, D-Bus, and OpenSSL libraries.
  Or use the AppImage.

## Where data lives

- Settings: `~/.config/Bookreader/`
- Models, voices, books (`BookReader_Data/`):
  - next to the executable for a portable layout (writable folder), or
  - `~/.config/Bookreader/BookReader_Data/` when installed system-wide
    (`.deb`/`.rpm` under `/usr/bin`) or run from a read-only AppImage mount.
- `BOOKREADER_CONFIG_DIR` / `BOOKREADER_DATA_DIR` override both locations.

System media keys work through MPRIS/D-Bus (`souvlaki`), "open folder" and
external links go through `xdg-open`, and audio export holds a logind
sleep inhibitor via `systemd-inhibit` when available.

## Build from source

See `build.sh` in this folder for the Debian/Ubuntu and Fedora package
lists, then run:

```sh
linux/build.sh            # .deb + .AppImage
linux/build.sh rpm        # .rpm (Fedora)
```

Voice cloning (Qwen3-TTS) is CPU-only in the default build;
`TAURI_FEATURES=qwen-cuda linux/build.sh` enables CUDA on NVIDIA machines.
