use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION};
use reqwest::Response;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::error::UpdateError;
use crate::semver::Version;
use crate::source::{
    normalize_sha256_hex, parse_custom_manifest, parse_github_release, parse_sha256_file,
    GitHubSelection, SecretToken, UpdateSource, EXE_ASSET_NAME, MAX_METADATA_BYTES,
    MAX_SHA256_FILE_BYTES,
};
use crate::url_policy::validate_update_url;

pub const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;
pub const STAGED_EXE_FILENAME: &str = "ggclient-agent.new.exe";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCheckReport {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub source: String,
    pub staged_path: Option<String>,
    pub error: Option<String>,
}

pub struct UpdateClient {
    source: UpdateSource,
    http: reqwest::Client,
    max_download_bytes: u64,
}

impl fmt::Debug for UpdateClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateClient")
            .field("source", &self.source)
            .field("max_download_bytes", &self.max_download_bytes)
            .finish()
    }
}

enum FetchOutcome {
    Candidate(DownloadCandidate),
    Ignore { version: Version, reason: String },
}

struct DownloadCandidate {
    version: Version,
    exe_url: Url,
    expected_sha256: Option<String>,
    sha256_url: Option<Url>,
}

impl UpdateClient {
    pub fn new(source: UpdateSource) -> Result<Self, UpdateError> {
        Self::with_limit(source, MAX_DOWNLOAD_BYTES)
    }

    /// Test constructor with an explicit download cap. Production callers use
    /// [`UpdateClient::new`], which caps downloads at 100 MB.
    pub(crate) fn with_limit(
        source: UpdateSource,
        max_download_bytes: u64,
    ) -> Result<Self, UpdateError> {
        if max_download_bytes == 0 {
            return Err(UpdateError::Config(
                "download size limit must be greater than zero".into(),
            ));
        }
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error(std::io::Error::other("too many update redirects"));
            }
            match validate_update_url(attempt.url().as_str()) {
                Ok(_) => attempt.follow(),
                Err(_) => attempt.error(std::io::Error::other(
                    "update redirect must use https (or localhost http)",
                )),
            }
        });
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(redirect_policy)
            .user_agent(format!("ggclient-agent/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| {
                UpdateError::Network(format!(
                    "failed to build HTTP client: {}",
                    err.without_url()
                ))
            })?;
        Ok(Self {
            source,
            http,
            max_download_bytes,
        })
    }

    pub fn source_kind(&self) -> &'static str {
        self.source.kind()
    }

    /// Checks the configured source for a newer stable version. When a newer
    /// version exists, downloads the executable to
    /// `<state_dir>/updates/<version>/ggclient-agent.new.exe` and only exposes
    /// that path after SHA-256 verification. Runtime/network failures are
    /// recorded in `error` and returned as an `Ok` report.
    pub async fn check_and_stage(
        &self,
        current_version: &Version,
        state_dir: &Path,
    ) -> UpdateCheckReport {
        let mut report = UpdateCheckReport {
            current_version: current_version.to_string(),
            latest_version: None,
            update_available: false,
            source: self.source.kind().to_string(),
            staged_path: None,
            error: None,
        };

        let fetched = match self.fetch_outcome().await {
            Ok(outcome) => outcome,
            Err(err) => {
                report.error = Some(err.to_string());
                tracing::warn!(
                    event = "update.check_failed",
                    source = self.source.kind(),
                    current_version = %current_version,
                    error = %err,
                    "update check failed; running version remains untouched"
                );
                return report;
            }
        };

        let candidate = match fetched {
            FetchOutcome::Ignore { version, reason } => {
                report.latest_version = Some(version.to_string());
                report.error = Some(reason.clone());
                tracing::warn!(
                    event = "update.ignored",
                    source = self.source.kind(),
                    current_version = %current_version,
                    latest_version = %version,
                    error = %reason,
                    "update candidate ignored; running version remains untouched"
                );
                return report;
            }
            FetchOutcome::Candidate(candidate) => candidate,
        };

        report.latest_version = Some(candidate.version.to_string());
        if candidate.version <= *current_version {
            tracing::info!(
                event = "update.up_to_date",
                source = self.source.kind(),
                current_version = %current_version,
                latest_version = %candidate.version,
                "latest version is not newer; no update"
            );
            return report;
        }
        report.update_available = true;

        match self.download_and_stage(&candidate, state_dir).await {
            Ok(staged) => {
                report.staged_path = Some(staged.to_string_lossy().to_string());
                tracing::info!(
                    event = "update.staged",
                    source = self.source.kind(),
                    current_version = %current_version,
                    latest_version = %candidate.version,
                    staged_path = %staged.display(),
                    "update downloaded, checksum verified and staged"
                );
            }
            Err(err) => {
                report.error = Some(err.to_string());
                tracing::warn!(
                    event = "update.stage_failed",
                    source = self.source.kind(),
                    current_version = %current_version,
                    latest_version = %candidate.version,
                    error = %err,
                    "update download/verification failed; running version remains untouched"
                );
            }
        }
        report
    }

    async fn fetch_outcome(&self) -> Result<FetchOutcome, UpdateError> {
        match &self.source {
            UpdateSource::CustomManifest { manifest_url } => {
                let req = self
                    .http
                    .get(manifest_url.as_str())
                    .header(ACCEPT, HeaderValue::from_static("application/json"));
                let resp = self.send(req, "manifest request").await?;
                let body = self
                    .read_limited_body(resp, MAX_METADATA_BYTES, "manifest")
                    .await?;
                let parsed = parse_custom_manifest(&body)?;
                Ok(FetchOutcome::Candidate(DownloadCandidate {
                    version: parsed.version,
                    exe_url: parsed.exe_url,
                    expected_sha256: Some(parsed.sha256),
                    sha256_url: None,
                }))
            }
            UpdateSource::GitHubRelease { .. } => {
                let release_url = self
                    .source
                    .github_release_url()
                    .ok_or_else(|| UpdateError::Config("missing release URL".into()))?;
                let req = self
                    .http
                    .get(&release_url)
                    .header(
                        ACCEPT,
                        HeaderValue::from_static("application/vnd.github+json"),
                    )
                    .header(
                        "X-GitHub-Api-Version",
                        HeaderValue::from_static("2022-11-28"),
                    );
                let req = self.apply_github_auth(req)?;
                let resp = self.send(req, "GitHub release request").await?;
                let body = self
                    .read_limited_body(resp, MAX_METADATA_BYTES, "GitHub release")
                    .await?;
                match parse_github_release(&body)? {
                    GitHubSelection::Candidate(candidate) => {
                        Ok(FetchOutcome::Candidate(DownloadCandidate {
                            version: candidate.version,
                            exe_url: candidate.exe_url,
                            expected_sha256: None,
                            sha256_url: Some(candidate.sha256_url),
                        }))
                    }
                    GitHubSelection::Ignore { version, reason } => {
                        Ok(FetchOutcome::Ignore { version, reason })
                    }
                }
            }
        }
    }

    async fn resolve_expected_sha256(
        &self,
        candidate: &DownloadCandidate,
    ) -> Result<String, UpdateError> {
        if let Some(expected) = &candidate.expected_sha256 {
            return normalize_sha256_hex(expected);
        }
        let sha_url = candidate
            .sha256_url
            .as_ref()
            .ok_or_else(|| UpdateError::InvalidResponse("missing checksum asset URL".into()))?;
        let req = self
            .http
            .get(sha_url.as_str())
            .header(ACCEPT, HeaderValue::from_static("application/octet-stream"));
        let req = self.apply_github_auth(req)?;
        let resp = self.send(req, "checksum request").await?;
        let body = self
            .read_limited_body(resp, MAX_SHA256_FILE_BYTES, "checksum")
            .await?;
        let text = String::from_utf8(body).map_err(|_| {
            UpdateError::InvalidResponse("checksum asset is not valid UTF-8 text".into())
        })?;
        parse_sha256_file(&text, EXE_ASSET_NAME)
    }

    async fn download_and_stage(
        &self,
        candidate: &DownloadCandidate,
        state_dir: &Path,
    ) -> Result<PathBuf, UpdateError> {
        let expected_sha256 = self.resolve_expected_sha256(candidate).await?;
        let dir = state_dir
            .join("updates")
            .join(candidate.version.to_string());
        tokio::fs::create_dir_all(&dir).await?;
        let staged_path = dir.join(STAGED_EXE_FILENAME);
        let part_path = dir.join(format!("{STAGED_EXE_FILENAME}.part"));
        if tokio::fs::try_exists(&part_path).await.unwrap_or(false) {
            let _ = tokio::fs::remove_file(&part_path).await;
        }

        let req = self
            .http
            .get(candidate.exe_url.as_str())
            .header(ACCEPT, HeaderValue::from_static("application/octet-stream"));
        let req = self.apply_github_auth(req)?;
        let mut resp = self.send(req, "executable download").await?;

        if let Some(length) = resp.content_length() {
            if length > self.max_download_bytes {
                return Err(UpdateError::DownloadTooLarge {
                    limit: self.max_download_bytes,
                });
            }
        }

        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        loop {
            let chunk = match resp.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(err) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(UpdateError::Network(format!(
                        "download read failed: {}",
                        err.without_url()
                    )));
                }
            };
            total = total.saturating_add(chunk.len() as u64);
            if total > self.max_download_bytes {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(UpdateError::DownloadTooLarge {
                    limit: self.max_download_bytes,
                });
            }
            hasher.update(&chunk);
            if let Err(err) = file.write_all(&chunk).await {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(err.into());
            }
        }
        if let Err(err) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(err.into());
        }
        drop(file);

        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(&expected_sha256) {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&staged_path).await;
            tracing::warn!(
                event = "update.checksum_mismatch",
                source = self.source.kind(),
                latest_version = %candidate.version,
                "downloaded executable SHA-256 mismatch; staged file discarded"
            );
            return Err(UpdateError::ChecksumMismatch);
        }
        if tokio::fs::try_exists(&staged_path).await.unwrap_or(false) {
            tokio::fs::remove_file(&staged_path).await?;
        }
        tokio::fs::rename(&part_path, &staged_path).await?;
        Ok(staged_path)
    }

    fn apply_github_auth(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, UpdateError> {
        match (self.source.is_github(), self.source.github_token()) {
            (true, Some(token)) => {
                let mut req = req;
                let mut value = HeaderValue::from_str(&format!("Bearer {}", token.as_str()))
                    .map_err(|_| {
                        UpdateError::Config("GitHub token is not a valid header value".into())
                    })?;
                value.set_sensitive(true);
                req = req.header(AUTHORIZATION, value);
                Ok(req)
            }
            _ => Ok(req),
        }
    }

    async fn send(
        &self,
        req: reqwest::RequestBuilder,
        context: &str,
    ) -> Result<Response, UpdateError> {
        let resp = req.send().await.map_err(|err| {
            UpdateError::Network(format!("{context} failed: {}", err.without_url()))
        })?;
        if !resp.status().is_success() {
            return Err(UpdateError::HttpStatus(resp.status().as_u16()));
        }
        Ok(resp)
    }

    async fn read_limited_body(
        &self,
        mut resp: Response,
        limit: u64,
        context: &str,
    ) -> Result<Vec<u8>, UpdateError> {
        if let Some(length) = resp.content_length() {
            if length > limit {
                return Err(UpdateError::DownloadTooLarge { limit });
            }
        }
        let mut body = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() as u64 + chunk.len() as u64 > limit {
                        return Err(UpdateError::DownloadTooLarge { limit });
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => {
                    return Err(UpdateError::Network(format!(
                        "{context} read failed: {}",
                        err.without_url()
                    )))
                }
            }
        }
        if body.is_empty() {
            return Err(UpdateError::InvalidResponse(format!(
                "{context} response body was empty"
            )));
        }
        Ok(body)
    }
}

#[allow(dead_code)]
fn _token_type_check(token: Option<&SecretToken>) -> Option<&SecretToken> {
    token
}
