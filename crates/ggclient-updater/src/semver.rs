use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemverError(pub String);

impl std::fmt::Display for SemverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SemverError {}

/// Semantic version with build metadata intentionally ignored for precedence,
/// matching SemVer 2.0.0 comparison rules for `major.minor.patch[-prerelease]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<PrereleaseId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PrereleaseId {
    Numeric(u64),
    Alpha(String),
}

impl Version {
    pub fn parse(input: &str) -> Result<Self, SemverError> {
        let text = input.trim();
        if text.is_empty() {
            return Err(SemverError("version must not be empty".into()));
        }
        let (without_build, build) = match text.split_once('+') {
            Some((core, build)) => (core, Some(build)),
            None => (text, None),
        };
        if let Some(build) = build {
            if build.is_empty()
                || build.split('.').any(|part| {
                    part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
            {
                return Err(SemverError("invalid build metadata".into()));
            }
        }
        let (core, prerelease_raw) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parse_core_number(parts.next(), "major")?;
        let minor = parse_core_number(parts.next(), "minor")?;
        let patch = parse_core_number(parts.next(), "patch")?;
        if parts.next().is_some() {
            return Err(SemverError(
                "version must have exactly major.minor.patch".into(),
            ));
        }
        let mut prerelease = Vec::new();
        if let Some(pre) = prerelease_raw {
            if pre.is_empty() {
                return Err(SemverError(
                    "prerelease identifier must not be empty".into(),
                ));
            }
            for id in pre.split('.') {
                if id.is_empty() {
                    return Err(SemverError(
                        "prerelease identifier must not be empty".into(),
                    ));
                }
                if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    return Err(SemverError("invalid prerelease identifier".into()));
                }
                if id.chars().all(|c| c.is_ascii_digit()) {
                    if id.len() > 1 && id.starts_with('0') {
                        return Err(SemverError(
                            "numeric prerelease identifier must not have leading zeros".into(),
                        ));
                    }
                    let value = id.parse::<u64>().map_err(|_| {
                        SemverError("numeric prerelease identifier is too large".into())
                    })?;
                    prerelease.push(PrereleaseId::Numeric(value));
                } else {
                    prerelease.push(PrereleaseId::Alpha(id.to_string()));
                }
            }
        }
        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    /// Parses a release tag, stripping one leading `v` as produced by the
    /// release workflow (`v0.2.0`).
    pub fn parse_tag(tag: &str) -> Result<Self, SemverError> {
        let trimmed = tag.trim();
        let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
        Self::parse(without_v)
    }

    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

fn parse_core_number(part: Option<&str>, name: &str) -> Result<u64, SemverError> {
    let part = part.ok_or_else(|| SemverError(format!("missing {name} version component")))?;
    if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
        return Err(SemverError(format!("invalid {name} version component")));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(SemverError(format!(
            "{name} version component must not have leading zeros"
        )));
    }
    part.parse::<u64>()
        .map_err(|_| SemverError(format!("{name} version component is too large")))
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            write!(f, "-")?;
            for (index, id) in self.prerelease.iter().enumerate() {
                if index > 0 {
                    write!(f, ".")?;
                }
                match id {
                    PrereleaseId::Numeric(value) => write!(f, "{value}")?,
                    PrereleaseId::Alpha(value) => write!(f, "{value}")?,
                }
            }
        }
        Ok(())
    }
}

impl std::fmt::Display for PrereleaseId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Numeric(value) => write!(f, "{value}"),
            Self::Alpha(value) => f.write_str(value),
        }
    }
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => std::cmp::Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => std::cmp::Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => {}
            non_equal => return non_equal,
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    match a.cmp(b) {
                        Ordering::Equal => {}
                        non_equal => return non_equal,
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl FromStr for Version {
    type Err = SemverError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Version::parse(&raw).map_err(serde::de::Error::custom)
    }
}
