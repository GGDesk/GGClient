use url::Url;

/// Enforces HTTPS for update traffic. Plain HTTP is accepted only for
/// localhost development/test endpoints.
pub fn validate_update_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty".into());
    }
    let url = Url::parse(trimmed).map_err(|err| format!("invalid URL: {err}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not contain embedded credentials".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_localhost(host) => Ok(url),
        _ => Err("URL must use https (http is allowed only for localhost)".into()),
    }
}

pub fn is_localhost(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]"
}

/// Validates a GitHub `owner/repo` override and returns its trimmed form.
pub fn validate_repo(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let (owner, name) = trimmed
        .split_once('/')
        .ok_or_else(|| "repository must be in owner/repo form".to_string())?;
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || owner == "."
        || owner == ".."
        || name == "."
        || name == ".."
    {
        return Err("repository must be in owner/repo form".into());
    }
    let valid_part = |part: &str| {
        part.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !valid_part(owner) || !valid_part(name) {
        return Err("repository owner/name contains invalid characters".into());
    }
    Ok(trimmed.to_string())
}
