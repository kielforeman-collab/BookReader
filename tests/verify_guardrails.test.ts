import { describe, expect, it } from "vitest";
import androidWorkflowRaw from "../.github/workflows/android-build-and-release.yml?raw";
import mainActivityKtRaw from "../android/kotlin/MainActivity.kt?raw";
import playbackServiceKtRaw from "../android/kotlin/BookReaderPlaybackService.kt?raw";
import mediaKeysRsRaw from "../src-tauri/src/media_keys.rs?raw";
import libRsRaw from "../src-tauri/src/lib.rs?raw";
import verifyScriptRaw from "../scripts/verify.ps1?raw";
import linuxBuildShRaw from "../linux/build.sh?raw";
import macosWorkflowRaw from "../.github/workflows/macos-test-and-release.yml?raw";

interface SpawnSyncResult {
  status: number | null;
  stdout: string;
  stderr: string;
  error?: unknown;
}

interface ChildProcessModule {
  spawnSync(
    command: string,
    args: string[],
    options: { encoding: "utf8"; windowsHide?: boolean },
  ): SpawnSyncResult;
}

interface FsModule {
  mkdtempSync(prefix: string): string;
  writeFileSync(path: string, data: string, encoding: "utf8"): void;
  rmSync(path: string, options: { recursive: boolean; force: boolean }): void;
}

interface OsModule {
  tmpdir(): string;
}

interface PathModule {
  join(...parts: string[]): string;
}

function extractVerifyStepFunction(script: string): string {
  const start = script.indexOf("function Invoke-VerifyStep");
  const end = script.indexOf("Push-Location $RepoRoot");
  if (start === -1 || end === -1 || end <= start) {
    throw new Error("Could not locate Invoke-VerifyStep function in scripts/verify.ps1");
  }
  return script.slice(start, end).trim();
}

describe("verification and CI workflow guardrails", () => {
  it("installs the clippy component whenever android CI runs cargo clippy", () => {
    expect(androidWorkflowRaw).toContain("cargo clippy");
    expect(androidWorkflowRaw).toMatch(
      /uses:\s*dtolnay\/rust-toolchain@[^\r\n]+[\s\S]*?with:[\s\S]*?components:\s*clippy/,
    );
  });

  it("restores working directory, clears stale exit codes, and captures self-test stderr in verify.ps1", () => {
    expect(verifyScriptRaw).toContain("$global:LASTEXITCODE = $null");
    expect(verifyScriptRaw).toContain("Push-Location $RepoRoot");
    expect(verifyScriptRaw).toContain("Pop-Location");
    expect(verifyScriptRaw).toContain("--self-test 2>&1 | Out-String | Write-Host");
  });

  it("fails on missing commands after a prior passing step and surfaces piped stderr failures in PowerShell", async () => {
    const proc = (globalThis as unknown as { process?: { platform?: string } }).process;
    if (proc?.platform !== "win32") {
      return;
    }

    const cpId = "node:child_process";
    const fsId = "node:fs";
    const osId = "node:os";
    const pathId = "node:path";
    const cp = (await import(/* @vite-ignore */ cpId)) as ChildProcessModule;
    const fs = (await import(/* @vite-ignore */ fsId)) as FsModule;
    const os = (await import(/* @vite-ignore */ osId)) as OsModule;
    const path = (await import(/* @vite-ignore */ pathId)) as PathModule;

    const fnDef = extractVerifyStepFunction(verifyScriptRaw);
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "bookreader-verify-test-"));

    try {
      // 1. Regression check: a missing command after an exit-0 step must NOT pass via stale $LASTEXITCODE = 0
      const staleZeroPath = path.join(tmpDir, "stale_zero.ps1");
      fs.writeFileSync(
        staleZeroPath,
        [
          '$ErrorActionPreference = "Stop"',
          fnDef,
          'Invoke-VerifyStep "step-1-ok" { cmd /c "exit 0" }',
          'Invoke-VerifyStep "step-2-missing" { nonexistent_bookreader_cmd_xyz }',
          'Write-Host "UNEXPECTED_SUCCESS"',
        ].join("\r\n"),
        "utf8",
      );

      const missingRes = cp.spawnSync(
        "powershell.exe",
        ["-NoProfile", "-OutputFormat", "Text", "-ExecutionPolicy", "Bypass", "-File", staleZeroPath],
        { encoding: "utf8", windowsHide: true },
      );

      const missingOutput = `${missingRes.stdout}\n${missingRes.stderr}`;
      expect(missingRes.status).not.toBe(0);
      expect(missingOutput).not.toContain("UNEXPECTED_SUCCESS");
      expect(missingOutput).toContain("Verification failed at: step-2-missing");

      // 2. Regression check: stderr diagnostics piped with 2>&1 | Out-String | Write-Host stay visible on failure
      const stderrFailurePath = path.join(tmpDir, "stderr_failure.ps1");
      fs.writeFileSync(
        stderrFailurePath,
        [
          '$ErrorActionPreference = "Stop"',
          fnDef,
          'Invoke-VerifyStep "step-selftest" { cmd /c "echo SELF-TEST FAILED: simulated check 1>&2 & exit 1" 2>&1 | Out-String | Write-Host }',
        ].join("\r\n"),
        "utf8",
      );

      const stderrRes = cp.spawnSync(
        "powershell.exe",
        ["-NoProfile", "-OutputFormat", "Text", "-ExecutionPolicy", "Bypass", "-File", stderrFailurePath],
        { encoding: "utf8", windowsHide: true },
      );

      const stderrOutput = `${stderrRes.stdout}\n${stderrRes.stderr}`;
      expect(stderrRes.status).not.toBe(0);
      expect(stderrOutput).toContain("SELF-TEST FAILED: simulated check");
      expect(stderrOutput).toContain("Verification failed at: step-selftest (exit code 1)");
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("keeps Android JNI method signatures and cover/SAF Kotlin hooks in sync with Rust", () => {
    expect(mediaKeysRsRaw).toContain('"writeFileToContentUri"');
    expect(mediaKeysRsRaw).toContain('"(Ljava/lang/String;Ljava/lang/String;)J"');
    expect(mainActivityKtRaw).toContain("import java.io.FileInputStream");
    expect(mainActivityKtRaw).toContain(
      "fun writeFileToContentUri(srcFilePath: String, destUriString: String): Long",
    );

    expect(mediaKeysRsRaw).toContain('"updatePlaybackStateFromNative"');
    expect(mediaKeysRsRaw).toContain('"(Ljava/lang/String;Ljava/lang/String;ZZ)V"');
    expect(playbackServiceKtRaw).toContain("import android.graphics.Bitmap");
    expect(playbackServiceKtRaw).toContain("import android.graphics.BitmapFactory");
    expect(playbackServiceKtRaw).toContain("fun updatePlaybackStateFromNative(");
    expect(playbackServiceKtRaw).toContain("METADATA_KEY_ALBUM_ART");
    expect(playbackServiceKtRaw).toContain(".setLargeIcon(coverBitmap)");

    expect(mediaKeysRsRaw).toContain('"openExternalUrl"');
    expect(mediaKeysRsRaw).toContain('"(Ljava/lang/String;)V"');
    expect(mainActivityKtRaw).toContain("fun openExternalUrl(urlString: String)");

    expect(mediaKeysRsRaw).toContain('"updateAudioFocusPolicyFromNative"');
    expect(mediaKeysRsRaw).toContain('"(III)V"');
    expect(mediaKeysRsRaw).toContain(
      "Java_com_bookreader_android_BookReaderPlaybackService_nativeSetAudioDucking",
    );
    expect(playbackServiceKtRaw).toContain("fun updateAudioFocusPolicyFromNative(");
    expect(playbackServiceKtRaw).toContain("external fun nativeSetAudioDucking(ducked: Boolean)");
    expect(playbackServiceKtRaw).toContain(
      "setOnAudioFocusChangeListener(audioFocusChangeListener, mainHandler)",
    );
    expect(playbackServiceKtRaw).toContain("pausedByTransientFocusLoss");
    expect(playbackServiceKtRaw).toContain("awaitingTransientPauseAck");
    expect(playbackServiceKtRaw).toContain("pendingAutoResume");
    expect(playbackServiceKtRaw).toContain("if (currentPaused || currentPlaying)");
    expect(playbackServiceKtRaw).toContain("focusSuppressedByKeepPlaying");
    expect(playbackServiceKtRaw).toContain("AudioAttributes.CONTENT_TYPE_MUSIC");
    expect(playbackServiceKtRaw).toContain("AudioAttributes.CONTENT_TYPE_SPEECH");
  });

  it("registers bookmedia custom protocol asynchronously so ZIP/cover I/O never blocks the UI thread", () => {
    expect(libRsRaw).toContain('.register_asynchronous_uri_scheme_protocol("bookmedia"');
    expect(libRsRaw).not.toContain('.register_uri_scheme_protocol("bookmedia"');
  });

  it("keeps linux/build.sh LF-encoded with valid default bundle args and documents Linux in release notes", () => {
    expect(linuxBuildShRaw).not.toContain("\r\n");
    expect(linuxBuildShRaw).not.toContain("${@:-deb,appimage}");
    expect(linuxBuildShRaw).toContain("if [[ $# -eq 0 ]]; then");
    expect(linuxBuildShRaw).toContain("bundles=(deb appimage)");
    expect(macosWorkflowRaw).toContain("BookReader-linux-x86_64.AppImage");
  });
});
