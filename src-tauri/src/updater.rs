//! Lightweight GitHub Releases update checker (Path 1) and safe external URL validator.

use crate::models::UpdateCheckResult;
use serde::Deserialize;
use std::time::Duration;

pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/revisionhiep-create/BookReader/releases/latest";
pub const GITHUB_RELEASES_PAGE: &str =
    "https://github.com/revisionhiep-create/BookReader/releases/latest";
pub const ALLOWED_GITHUB_PREFIX: &str =
    "https://github.com/revisionhiep-create/BookReader/";

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GitHubReleasePayload {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

/// Parses a semantic version like `"v1.4.0"`, `"1.5.0-rc.1"`, or `"1.4"` into
/// `(major, minor, patch, is_stable)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, is_stable) = match without_build.split_once('-') {
        Some((head, pre)) => {
            if pre.trim().is_empty() {
                return None;
            }
            (head, false)
        }
        None => (without_build, true),
    };
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch: u64 = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, is_stable))
}

/// Returns `true` when `latest` is strictly newer than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some(cur) = parse_semver(current) else {
        return false;
    };
    let Some(lat) = parse_semver(latest) else {
        return false;
    };
    lat > cur
}

/// Maps the runtime platform and CPU architecture to its versionless GitHub Release asset name.
pub fn expected_asset_name(platform: &str, arch: &str) -> &'static str {
    match (platform, arch) {
        ("windows", _) => "BookReader.exe",
        ("macos", "aarch64") => "BookReader-macos-arm64-portable.dmg",
        ("macos", _) => "BookReader-macos-x64-portable.dmg",
        ("android", "x86_64") => "BookReader-android-x86_64.apk",
        ("android", _) => "BookReader-android-arm64.apk",
        ("ios", _) => "",
        ("linux", "aarch64") => "BookReader-linux-arm64.AppImage",
        ("linux", _) => "BookReader-linux-x86_64.AppImage",
        _ => "",
    }
}

/// Ensures an external URL strictly targets the BookReader GitHub repository and contains no
/// control characters, whitespace, path traversal, or shell/HTML metacharacters.
pub fn validate_allowed_external_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if !trimmed.starts_with(ALLOWED_GITHUB_PREFIX) {
        return Err("External URL must point to the BookReader GitHub repository".to_string());
    }
    if trimmed.contains("..") {
        return Err("External URL must not contain parent path traversal".to_string());
    }
    if trimmed.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                '"' | '\'' | '`' | '$' | '&' | '|' | ';' | '<' | '>' | '\\'
            )
    }) {
        return Err("External URL contains unsafe characters".to_string());
    }
    Ok(trimmed.to_string())
}

/// Condenses Markdown release notes into a readable excerpt for the Settings update card.
pub fn summarize_release_notes(body: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches('#')
            .trim()
            .replace("**", "")
            .replace('`', "");
        if cleaned.is_empty() {
            continue;
        }
        lines.push(cleaned);
        if lines.len() >= 6 {
            break;
        }
    }
    let joined = lines.join("\n");
    const MAX_CHARS: usize = 480;
    if joined.chars().count() <= MAX_CHARS {
        joined
    } else {
        let mut clipped: String = joined.chars().take(MAX_CHARS - 1).collect();
        clipped.push('…');
        clipped
    }
}

/// Parses a GitHub `releases/latest` JSON payload into a normalized `UpdateCheckResult`.
pub fn parse_github_release_response(
    current_version: &str,
    platform: &str,
    arch: &str,
    json_body: &str,
) -> Result<UpdateCheckResult, String> {
    let payload: GitHubReleasePayload = serde_json::from_str(json_body)
        .map_err(|e| format!("Invalid GitHub release payload: {e}"))?;

    let normalized_current = current_version.trim().trim_start_matches(['v', 'V']).to_string();
    let normalized_latest = payload
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if normalized_latest.is_empty() || parse_semver(&normalized_latest).is_none() {
        return Err("GitHub release tag is not a valid version".to_string());
    }

    let release_url = validate_allowed_external_url(&payload.html_url)
        .unwrap_or_else(|_| GITHUB_RELEASES_PAGE.to_string());

    let target_asset = expected_asset_name(platform, arch);
    let matched_download = if !target_asset.is_empty() {
        payload
            .assets
            .iter()
            .find(|a| a.name == target_asset)
            .and_then(|a| validate_allowed_external_url(&a.browser_download_url).ok())
    } else {
        None
    };

    let (download_url, asset_name) = match matched_download {
        Some(url) => (url, target_asset.to_string()),
        None => (release_url.clone(), String::new()),
    };

    let update_available = is_newer_version(&normalized_current, &normalized_latest);
    let release_notes = payload
        .body
        .as_deref()
        .map(summarize_release_notes)
        .unwrap_or_default();

    Ok(UpdateCheckResult {
        current_version: normalized_current,
        latest_version: normalized_latest,
        update_available,
        release_url,
        download_url,
        asset_name,
        release_notes,
        published_at: payload.published_at,
    })
}

/// Fetches the latest published release from GitHub with a short timeout.
pub async fn fetch_latest_release(
    client: &reqwest::Client,
    current_version: &str,
    platform: &str,
    arch: &str,
) -> Result<UpdateCheckResult, String> {
    let user_agent = format!("BookReader/{current_version}");
    let resp = client
        .get(GITHUB_LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", user_agent)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub Releases: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub Releases returned HTTP {}", resp.status().as_u16()));
    }

    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading GitHub release response: {e}"))?;

    parse_github_release_response(current_version, platform, arch, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison_handle_prefixes_and_prereleases() {
        assert_eq!(parse_semver("1.4.0"), Some((1, 4, 0, true)));
        assert_eq!(parse_semver("v1.10.2"), Some((1, 10, 2, true)));
        assert_eq!(parse_semver("V2.0"), Some((2, 0, 0, true)));
        assert_eq!(parse_semver("1.5.0-rc.1+build7"), Some((1, 5, 0, false)));
        assert_eq!(parse_semver("not-a-version"), None);
        assert_eq!(parse_semver("1.4.0-"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);

        assert!(is_newer_version("1.4.0", "v1.5.0"));
        assert!(is_newer_version("1.9.0", "1.10.0"));
        assert!(is_newer_version("1.5.0-rc.1", "1.5.0"));
        assert!(!is_newer_version("1.5.0", "1.5.0-rc.1"));
        assert!(!is_newer_version("1.4.0", "1.4.0"));
        assert!(!is_newer_version("1.5.0", "1.4.9"));
        assert!(!is_newer_version("1.4.0", "invalid"));
    }

    #[test]
    fn maps_expected_platform_and_arch_assets() {
        assert_eq!(expected_asset_name("windows", "x86_64"), "BookReader.exe");
        assert_eq!(
            expected_asset_name("macos", "aarch64"),
            "BookReader-macos-arm64-portable.dmg"
        );
        assert_eq!(
            expected_asset_name("macos", "x86_64"),
            "BookReader-macos-x64-portable.dmg"
        );
        assert_eq!(
            expected_asset_name("android", "aarch64"),
            "BookReader-android-arm64.apk"
        );
        assert_eq!(
            expected_asset_name("android", "x86_64"),
            "BookReader-android-x86_64.apk"
        );
        assert_eq!(
            expected_asset_name("linux", "x86_64"),
            "BookReader-linux-x86_64.AppImage"
        );
        assert_eq!(
            expected_asset_name("linux", "aarch64"),
            "BookReader-linux-arm64.AppImage"
        );
    }

    #[test]
    fn external_url_validator_enforces_repo_allowlist_and_blocks_injection() {
        assert!(
            validate_allowed_external_url(
                "https://github.com/revisionhiep-create/BookReader/releases/download/v1.5.0/BookReader.exe"
            )
            .is_ok()
        );
        assert!(validate_allowed_external_url("https://evil.example/BookReader.exe").is_err());
        assert!(
            validate_allowed_external_url(
                "https://github.com/revisionhiep-create/OtherRepo/releases/latest"
            )
            .is_err()
        );
        assert!(
            validate_allowed_external_url(
                "https://github.com/revisionhiep-create/BookReader/releases/latest && calc.exe"
            )
            .is_err()
        );
        assert!(
            validate_allowed_external_url(
                "https://github.com/revisionhiep-create/BookReader/releases/latest\"onclick=alert(1)"
            )
            .is_err()
        );
        assert!(
            validate_allowed_external_url(
                "https://github.com/revisionhiep-create/BookReader/../../other-org/repo"
            )
            .is_err()
        );
        assert!(
            validate_allowed_external_url(
                "https://github.com/revisionhiep-create/BookReader/releases/latest\n"
            )
            .is_ok() // trimmed cleanly without inner whitespace
        );
    }

    #[test]
    fn parses_github_release_json_with_matching_and_fallback_assets() {
        let json = r###"{
            "tag_name": "v1.5.0",
            "html_url": "https://github.com/revisionhiep-create/BookReader/releases/tag/v1.5.0",
            "published_at": "2026-12-10T22:00:00Z",
            "body": "## BookReader v1.5.0\n\n- **Redesigned Settings** with clean tabs\n- Added quiet update notifications",
            "assets": [
                {
                    "name": "BookReader.exe",
                    "browser_download_url": "https://github.com/revisionhiep-create/BookReader/releases/download/v1.5.0/BookReader.exe"
                },
                {
                    "name": "BookReader-macos-arm64-portable.dmg",
                    "browser_download_url": "https://github.com/revisionhiep-create/BookReader/releases/download/v1.5.0/BookReader-macos-arm64-portable.dmg"
                },
                {
                    "name": "BookReader-android-arm64.apk",
                    "browser_download_url": "https://evil.example/tampered.apk"
                }
            ]
        }"###;

        let win = parse_github_release_response("1.4.0", "windows", "x86_64", json).unwrap();
        assert!(win.update_available);
        assert_eq!(win.current_version, "1.4.0");
        assert_eq!(win.latest_version, "1.5.0");
        assert_eq!(win.asset_name, "BookReader.exe");
        assert_eq!(
            win.download_url,
            "https://github.com/revisionhiep-create/BookReader/releases/download/v1.5.0/BookReader.exe"
        );
        assert!(win.release_notes.contains("Redesigned Settings"));

        // Untrusted asset URL falls back safely to the release page
        let android = parse_github_release_response("1.4.0", "android", "aarch64", json).unwrap();
        assert!(android.update_available);
        assert_eq!(android.asset_name, "");
        assert_eq!(android.download_url, android.release_url);

        // Same version reports update_available = false
        let current = parse_github_release_response("1.5.0", "macos", "aarch64", json).unwrap();
        assert!(!current.update_available);
        assert_eq!(current.asset_name, "BookReader-macos-arm64-portable.dmg");
    }
}
