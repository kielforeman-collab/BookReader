# BookReader for iOS (Simulator build)

This folder holds iOS-specific Tauri configuration and the unsigned
iOS Simulator build script, mirroring the `android/`, `macos/`, and
`linux/` platform folders.

## Status

- CI builds an **unsigned iOS Simulator** `.app` on a GitHub macOS runner
  (Xcode preinstalled) to prove the codebase compiles and links for iOS.
- **Not included:** code signing, installing on a real iPhone, TestFlight,
  or App Store distribution. Those require a paid Apple Developer account
  and are a maintainer decision.
- Voice cloning (Qwen3-TTS) and OS media keys are desktop-only, matching
  Android: iOS uses the built-in Phonon/Pocket voices. Data lives in the
  app sandbox (`app_data_dir`), like Android.

## Building on a Mac

```bash
rustup target add aarch64-apple-ios-sim
./ios/build_ios_sim.sh
```

The generated Xcode project lives in `src-tauri/gen/apple/` (gitignored,
created by `tauri ios init` on first build, same as Android).
