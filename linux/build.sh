#!/usr/bin/env bash
# Build BookReader for Linux (.deb + .AppImage by default).
#
# Prerequisites (Debian/Ubuntu):
#   sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev \
#     libayatana-appindicator3-dev librsvg2-dev libssl-dev \
#     libasound2-dev libxdo-dev libdbus-1-dev patchelf file build-essential
# Prerequisites (Fedora):
#   sudo dnf install webkit2gtk4.1-devel gtk3-devel \
#     libappindicator-gtk3-devel librsvg2-devel openssl-devel \
#     alsa-lib-devel libxdo-devel dbus-devel patchelf file \
#     gcc gcc-c++ make rpm-build   # rpm-build only for the rpm bundle
#
# Usage:
#   linux/build.sh                # deb + appimage
#   linux/build.sh rpm            # rpm only (e.g. on Fedora)
#   linux/build.sh deb appimage rpm
#
# Voice cloning (Qwen3-TTS) runs on CPU by default. On an NVIDIA machine,
# pass TAURI_FEATURES=qwen-cuda to build with CUDA acceleration instead.
set -euo pipefail

cd "$(dirname "$0")/.."

if [[ $# -eq 0 ]]; then
  bundles=(deb appimage)
else
  bundles=("$@")
fi
for bundle in "${bundles[@]}"; do
  case "$bundle" in
    deb|appimage|rpm) ;;
    *)
      echo "Unknown bundle: $bundle (expected deb, appimage, or rpm)" >&2
      exit 2
      ;;
  esac
done
# Join args with commas for --bundles a,b,c
IFS=,
bundle_list="${bundles[*]}"
unset IFS

features=()
if [[ -n "${TAURI_FEATURES:-}" ]]; then
  features=(--features "$TAURI_FEATURES")
fi

npm ci
npx tauri build \
  --bundles "$bundle_list" \
  --config linux/tauri.linux.conf.json \
  "${features[@]}"

echo
echo "Artifacts:"
find src-tauri/target/release/bundle -maxdepth 2 -type f \
  \( -name '*.deb' -o -name '*.AppImage' -o -name '*.rpm' \) -print
