//! Portable auto-update core for GGClient Agent.
//!
//! Implements custom manifest and GitHub Releases metadata parsing, SemVer
//! precedence, URL HTTPS policy, bounded streaming download with mandatory
//! SHA-256 verification before staging, portable executable swap/rollback, and
//! restart orchestration through a `ServiceRestarter` trait. Windows service
//! restart (`sc.exe`) lives in `ggclient-platform-windows`.

pub mod apply;
pub mod client;
pub mod error;
pub mod semver;
pub mod source;
pub mod swap;
pub mod url_policy;

#[cfg(test)]
mod tests;

pub use apply::{apply_staged_update, ApplyReceipt, ServiceRestarter};
pub use client::{UpdateCheckReport, UpdateClient, MAX_DOWNLOAD_BYTES, STAGED_EXE_FILENAME};
pub use error::UpdateError;
pub use semver::{PrereleaseId, SemverError, Version};
pub use source::{
    parse_custom_manifest, parse_github_release, parse_sha256_file, select_github_release,
    GitHubAsset, GitHubRelease, GitHubSelection, ParsedManifest, ReleaseCandidate, SecretToken,
    UpdateSource, DEFAULT_UPDATE_REPO, EXE_ASSET_NAME, SHA256_ASSET_NAME,
};
pub use swap::{rollback_swap, swap_exe, SwapReceipt};
pub use url_policy::{is_localhost, validate_repo, validate_update_url};
