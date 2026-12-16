#!/usr/bin/env bash
# Build BookReader for the iOS Simulator (unsigned).
#
# Prerequisites: macOS with Xcode + command line tools, Node 22, Rust with
# the aarch64-apple-ios-sim target (rustup target add aarch64-apple-ios-sim).
#
# This produces an unsigned simulator .app for CI verification only.
# Installing on a real iPhone, TestFlight, and the App Store require an
# Apple Developer account and code signing, which are out of scope here.
set -euo pipefail

cd "$(dirname "$0")/.."

npm ci

if [[ ! -d src-tauri/gen/apple ]]; then
  npx tauri ios init --ci --skip-targets-install --config ios/tauri.ios.conf.json
fi

# Unsigned simulator build: no development team / signing identity needed.
export CODE_SIGNING_ALLOWED=NO
export CODE_SIGNING_REQUIRED=NO

npx tauri ios build --target aarch64-sim --config ios/tauri.ios.conf.json

echo
echo "Artifacts:"
find src-tauri/gen/apple -name "*.app" -maxdepth 6 -print
