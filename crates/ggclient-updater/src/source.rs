use std::fmt;

use serde::Deserialize;
use url::Url;

use crate::error::UpdateError;
use crate::semver::Version;
use crate::url_policy::{validate_repo, validate_update_url};

pub const DEFAULT_UPDATE_REPO: &str = "GGDesk/GGClient";
pub const EXE_ASSET_NAME: &str = "ggclient-agent.exe";
pub const SHA256_ASSET_NAME: &str = "ggclient-agent.exe.sha256";
pub const GITHUB_API_BASE: &str = "https://api.github.com";
pub const MAX_METADATA_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_SHA256_FILE_BYTES: u64 = 64 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("GitHub token must not be empty".into());
        }
        if trimmed
            .chars()
            .any(|c| c.is_control() || c.is_ascii_whitespace())
        {
            return Err("GitHub token must not contain whitespace or control characters".into());
        }
        Ok(Self(trimmed.to_string()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone)]
pub enum UpdateSource {
    CustomManifest {
        manifest_url: Url,
    },
    GitHubRelease {
        repo: String,
        token: Option<SecretToken>,
        api_base: Url,
    },
}

impl fmt::Debug for UpdateSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CustomManifest { .. } => f
                .debug_struct("CustomManifest")
                .field("manifest_url", &"<redacted>")
                .finish(),
            Self::GitHubRelease { token, .. } => f
                .debug_struct("GitHubRelease")
                .field("repo", &"<redacted>")
                .field("api_base", &"<redacted>")
                .field("token", &token.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

impl UpdateSource {
    pub fn custom(raw_url: &str) -> Result<Self, String> {
        let manifest_url = validate_update_url(raw_url)?;
        Ok(Self::CustomManifest { manifest_url })
    }

    pub fn github(raw_repo: Option<&str>, token: Option<&str>) -> Result<Self, String> {
        let api_base = Url::parse(GITHUB_API_BASE)
            .map_err(|_| "invalid built-in GitHub API base URL".to_string())?;
        Self::github_with_base(raw_repo, token, api_base)
    }

    /// Internal/testable constructor allowing the GitHub API base to point at
    /// an in-process stub. Production configuration always uses
    /// [`UpdateSource::github`], which targets `https://api.github.com`.
    #[doc(hidden)]
    pub(crate) fn github_with_base(
        raw_repo: Option<&str>,
        token: Option<&str>,
        api_base: Url,
    ) -> Result<Self, String> {
        let repo = match raw_repo {
            Some(repo) if !repo.trim().is_empty() => validate_repo(repo)?,
            _ => DEFAULT_UPDATE_REPO.to_string(),
        };
        let token = match token {
            Some(token) if !token.trim().is_empty() => Some(SecretToken::new(token)?),
            _ => None,
        };
        let api_base = validate_update_url(api_base.as_str())
            .map_err(|err| format!("GitHub API base URL rejected: {err}"))?;
        Ok(Self::GitHubRelease {
            repo,
            token,
            api_base,
        })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::CustomManifest { .. } => "custom_manifest",
            Self::GitHubRelease { .. } => "github_release",
        }
    }

    pub(crate) fn github_token(&self) -> Option<&SecretToken> {
        match self {
            Self::GitHubRelease { token, .. } => token.as_ref(),
            Self::CustomManifest { .. } => None,
        }
    }

    pub(crate) fn is_github(&self) -> bool {
        matches!(self, Self::GitHubRelease { .. })
    }

    pub(crate) fn github_release_url(&self) -> Option<String> {
        match self {
            Self::GitHubRelease { repo, api_base, .. } => Some(format!(
                "{}/repos/{repo}/releases/latest",
                api_base.as_str().trim_end_matches('/')
            )),
            Self::CustomManifest { .. } => None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    version: String,
    exe_url: String,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedManifest {
    pub version: Version,
    pub exe_url: Url,
    pub sha256: String,
}

pub fn parse_custom_manifest(bytes: &[u8]) -> Result<ParsedManifest, UpdateError> {
    let raw: RawManifest = serde_json::from_slice(bytes).map_err(|err| {
        UpdateError::InvalidResponse(format!("invalid custom manifest JSON: {err}"))
    })?;
    let version = Version::parse(&raw.version)
        .map_err(|err| UpdateError::InvalidResponse(format!("invalid manifest version: {err}")))?;
    let exe_url = validate_update_url(&raw.exe_url)
        .map_err(|err| UpdateError::InvalidResponse(format!("invalid manifest exe_url: {err}")))?;
    let sha256 = normalize_sha256_hex(&raw.sha256)?;
    Ok(ParsedManifest {
        version,
        exe_url,
        sha256,
    })
}

pub fn normalize_sha256_hex(raw: &str) -> Result<String, UpdateError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdateError::InvalidResponse(
            "sha256 must be exactly 64 hexadecimal characters".into(),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

pub fn parse_sha256_file(text: &str, expected_filename: &str) -> Result<String, UpdateError> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(filename) = parts.next() else {
            continue;
        };
        let filename = filename.trim_start_matches('*');
        if filename != expected_filename {
            continue;
        }
        let normalized = normalize_sha256_hex(hash)?;
        return Ok(normalized);
    }
    Err(UpdateError::InvalidResponse(format!(
        "sha256 file has no valid entry for {expected_filename}"
    )))
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub browser_download_url: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

impl GitHubAsset {
    fn resolved_url(&self) -> Result<Url, UpdateError> {
        let raw = if !self.url.trim().is_empty() {
            self.url.as_str()
        } else if let Some(browser) = &self.browser_download_url {
            browser.as_str()
        } else {
            return Err(UpdateError::InvalidResponse(format!(
                "asset {} has no download URL",
                self.name
            )));
        };
        validate_update_url(raw).map_err(|err| {
            UpdateError::InvalidResponse(format!("asset {} URL rejected: {err}", self.name))
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone)]
pub struct ReleaseCandidate {
    pub version: Version,
    pub exe_asset: GitHubAsset,
    pub exe_url: Url,
    pub sha256_asset: GitHubAsset,
    pub sha256_url: Url,
}

#[derive(Debug, Clone)]
pub enum GitHubSelection {
    Candidate(Box<ReleaseCandidate>),
    Ignore { version: Version, reason: String },
}

pub fn parse_github_release(bytes: &[u8]) -> Result<GitHubSelection, UpdateError> {
    let release: GitHubRelease = serde_json::from_slice(bytes).map_err(|err| {
        UpdateError::InvalidResponse(format!("invalid GitHub release JSON: {err}"))
    })?;
    select_github_release(release)
}

pub fn select_github_release(release: GitHubRelease) -> Result<GitHubSelection, UpdateError> {
    let version = Version::parse_tag(&release.tag_name).map_err(|err| {
        UpdateError::InvalidResponse(format!("invalid GitHub release tag: {err}"))
    })?;
    if release.draft || release.prerelease || version.is_prerelease() {
        return Ok(GitHubSelection::Ignore {
            version,
            reason: "GitHub release is not on the stable channel".into(),
        });
    }
    let exe_asset = release.assets.iter().find(|a| a.name == EXE_ASSET_NAME);
    let sha_asset = release.assets.iter().find(|a| a.name == SHA256_ASSET_NAME);
    let (Some(exe_asset), Some(sha256_asset)) = (exe_asset, sha_asset) else {
        let missing = if exe_asset.is_none() {
            EXE_ASSET_NAME
        } else {
            SHA256_ASSET_NAME
        };
        return Ok(GitHubSelection::Ignore {
            version,
            reason: format!("GitHub release is missing required asset {missing}"),
        });
    };
    if let Some(size) = exe_asset.size {
        if size > crate::client::MAX_DOWNLOAD_BYTES {
            return Ok(GitHubSelection::Ignore {
                version,
                reason: "GitHub release executable asset exceeds the 100 MB limit".into(),
            });
        }
    }
    let exe_url = exe_asset.resolved_url()?;
    let sha256_url = sha256_asset.resolved_url()?;
    Ok(GitHubSelection::Candidate(Box::new(ReleaseCandidate {
        version,
        exe_asset: exe_asset.clone(),
        exe_url,
        sha256_asset: sha256_asset.clone(),
        sha256_url,
    })))
}
