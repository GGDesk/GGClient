use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tempfile::tempdir;

use crate::apply::{apply_staged_update, ServiceRestarter};
use crate::client::{UpdateCheckReport, UpdateClient, MAX_DOWNLOAD_BYTES};
use crate::error::UpdateError;
use crate::semver::Version;
use crate::source::{
    parse_custom_manifest, select_github_release, GitHubAsset, GitHubRelease, GitHubSelection,
    UpdateSource, EXE_ASSET_NAME, SHA256_ASSET_NAME,
};
use crate::swap::{swap_exe, swap_exe_with_rename, SwapReceipt};
use crate::url_policy::{validate_repo, validate_update_url};

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    #[allow(dead_code)]
    body: String,
}

#[derive(Clone)]
struct StubResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    chunked: bool,
    declared_content_length: Option<u64>,
}

impl StubResponse {
    fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
            chunked: false,
            declared_content_length: None,
        }
    }

    fn json(body: String) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.into_bytes(),
            chunked: false,
            declared_content_length: None,
        }
    }
}

type Responder = Box<dyn Fn(CapturedRequest, &str) -> StubResponse + Send + Sync>;

struct StubServer {
    addr: String,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    stopping: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl StubServer {
    fn start(responder: Responder) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let addr = listener.local_addr().unwrap().to_string();
        let captured: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_thread = Arc::clone(&captured);
        let stopping = Arc::new(AtomicBool::new(false));
        let stopping_thread = Arc::clone(&stopping);
        let addr_thread = addr.clone();
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping_thread.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let Some(req) = read_http_request(&mut stream) else {
                    continue;
                };
                let request = CapturedRequest {
                    method: req.0.clone(),
                    path: req.1.clone(),
                    headers: req.2.clone(),
                    body: req.3.clone(),
                };
                captured_thread.lock().unwrap().push(request.clone());
                let response = responder(request, &addr_thread);
                write_subsequent(&mut stream, response);
            }
        });
        Self {
            addr,
            captured,
            stopping,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for StubServer {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Ok(wake) = TcpStream::connect(&self.addr) {
            let _ = wake.shutdown(std::net::Shutdown::Both);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn reason_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

fn write_subsequent(stream: &mut TcpStream, response: StubResponse) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason_for(response.status)
    );
    for (k, v) in &response.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if response.chunked {
        head.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
        let chunk = format!("{:x}\r\n", response.body.len());
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(chunk.as_bytes());
        let _ = stream.write_all(&response.body);
        let _ = stream.write_all(b"\r\n0\r\n\r\n");
    } else {
        let length = response
            .declared_content_length
            .unwrap_or(response.body.len() as u64);
        head.push_str(&format!(
            "Content-Length: {length}\r\nConnection: close\r\n\r\n"
        ));
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&response.body);
    }
    let _ = stream.flush();
}

fn read_http_request(
    stream: &mut TcpStream,
) -> Option<(String, String, HashMap<String, String>, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    let headers_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = headers_text.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            if k == "content-length" {
                content_length = v.parse().unwrap_or(0);
            }
            headers.insert(k, v);
        }
    }
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body =
        String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_length)])
            .to_string();
    Some((method, path, headers, body))
}

#[test]
fn semver_parse_compare_table_and_tags() {
    let ordered = [
        "0.1.0",
        "0.2.0-alpha",
        "0.2.0-alpha.1",
        "0.2.0-alpha.beta",
        "0.2.0-beta",
        "0.2.0-beta.2",
        "0.2.0-beta.11",
        "0.2.0-rc.1",
        "0.2.0",
        "0.2.1",
        "0.3.0",
        "1.0.0",
    ];
    let parsed: Vec<Version> = ordered.iter().map(|v| Version::parse(v).unwrap()).collect();
    for pair in parsed.windows(2) {
        assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
    }
    assert_eq!(
        Version::parse("1.2.3").unwrap(),
        Version::parse("1.2.3+build.7").unwrap()
    );
    assert!(Version::parse("1.2.3-rc.1").unwrap() < Version::parse("1.2.3").unwrap());
    assert!(!(Version::parse("2.0.0").unwrap() < Version::parse("1.9.9").unwrap()));
    assert_eq!(
        Version::parse("1.2.3-rc.1").unwrap().to_string(),
        "1.2.3-rc.1"
    );
    assert_eq!(Version::parse_tag("v0.2.0").unwrap().to_string(), "0.2.0");
    assert_eq!(
        Version::parse_tag("v1.0.0-rc.1").unwrap().to_string(),
        "1.0.0-rc.1"
    );
    for invalid in ["", "v", "1.2", "1.2.3.4", "01.2.3", "1.2.3-", "x.y.z"] {
        assert!(
            Version::parse(invalid).is_err(),
            "should reject {invalid:?}"
        );
    }
}

#[test]
fn custom_manifest_parse_valid_and_rejects_invalid_fields() {
    let hash = sha256_hex(b"exe");
    let manifest = format!(
        r#"{{"version":"0.3.0","exe_url":"https://example.test/ggclient-agent.exe","sha256":"{hash}"}}"#
    );
    let parsed = parse_custom_manifest(manifest.as_bytes()).unwrap();
    assert_eq!(parsed.version, Version::parse("0.3.0").unwrap());
    assert_eq!(
        parsed.exe_url.as_str(),
        "https://example.test/ggclient-agent.exe"
    );
    assert_eq!(parsed.sha256, hash);

    for bad in [
        r#"{"version":"0.3","exe_url":"https://example.test/a.exe","sha256":"aa"}"#.to_string(),
        format!(r#"{{"version":"0.3.0","exe_url":"http://example.test/a.exe","sha256":"{hash}"}}"#),
        r#"{"version":"0.3.0","exe_url":"https://example.test/a.exe","sha256":"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"}"#.to_string(),
        r#"{"version":"0.3.0","exe_url":"https://example.test/a.exe"}"#.into(),
    ] {
        assert!(parse_custom_manifest(bad.as_bytes()).is_err());
    }
}

#[test]
fn github_release_parse_asset_selection_and_missing_sha_no_update() {
    let release = GitHubRelease {
        tag_name: "v0.3.0".into(),
        draft: false,
        prerelease: false,
        assets: vec![
            GitHubAsset {
                name: "other.exe".into(),
                url: "https://example.test/other".into(),
                browser_download_url: None,
                size: None,
            },
            GitHubAsset {
                name: EXE_ASSET_NAME.into(),
                url: "https://example.test/assets/exe".into(),
                browser_download_url: None,
                size: Some(1024),
            },
            GitHubAsset {
                name: SHA256_ASSET_NAME.into(),
                url: "https://example.test/assets/sha".into(),
                browser_download_url: None,
                size: Some(64),
            },
        ],
    };
    match select_github_release(release).unwrap() {
        GitHubSelection::Candidate(candidate) => {
            assert_eq!(candidate.version.to_string(), "0.3.0");
            assert_eq!(candidate.exe_asset.name, EXE_ASSET_NAME);
            assert_eq!(candidate.sha256_asset.name, SHA256_ASSET_NAME);
            assert_eq!(
                candidate.exe_url.as_str(),
                "https://example.test/assets/exe"
            );
        }
        other => panic!("expected candidate, got {other:?}"),
    }

    let missing_sha = GitHubRelease {
        tag_name: "v0.3.0".into(),
        draft: false,
        prerelease: false,
        assets: vec![GitHubAsset {
            name: EXE_ASSET_NAME.into(),
            url: "https://example.test/assets/exe".into(),
            browser_download_url: None,
            size: None,
        }],
    };
    match select_github_release(missing_sha).unwrap() {
        GitHubSelection::Ignore { reason, .. } => assert!(reason.contains(SHA256_ASSET_NAME)),
        other => panic!("missing sha must produce no update, got {other:?}"),
    }

    let prerelease = GitHubRelease {
        tag_name: "v0.3.0-rc.1".into(),
        draft: false,
        prerelease: false,
        assets: vec![],
    };
    assert!(matches!(
        select_github_release(prerelease).unwrap(),
        GitHubSelection::Ignore { .. }
    ));
    let flagged = GitHubRelease {
        tag_name: "v0.3.0".into(),
        draft: false,
        prerelease: true,
        assets: vec![],
    };
    assert!(matches!(
        select_github_release(flagged).unwrap(),
        GitHubSelection::Ignore { .. }
    ));

    let json = r#"{"tag_name":"v0.4.0","assets":[{"name":"ggclient-agent.exe","url":"http://example.test/exe"},{"name":"ggclient-agent.exe.sha256","url":"https://example.test/sha"}]}"#;
    let err = crate::source::parse_github_release(json.as_bytes());
    assert!(matches!(err, Err(UpdateError::InvalidResponse(_))));
}

#[test]
fn url_policy_enforces_https_except_localhost_and_validates_repo() {
    assert!(validate_update_url("https://example.test/release.json").is_ok());
    assert!(validate_update_url("http://127.0.0.1:9999/release.json").is_ok());
    assert!(validate_update_url("http://localhost:9999/release.json").is_ok());
    assert!(validate_update_url("http://[::1]:9999/release.json").is_ok());
    assert!(validate_update_url("http://example.test/release.json").is_err());
    assert!(validate_update_url("ftp://example.test/release.json").is_err());
    assert!(validate_update_url("https://user:pass@example.test/a").is_err());
    assert!(UpdateSource::custom("http://example.test/a").is_err());
    assert!(UpdateSource::custom("https://example.test/a").is_ok());

    assert_eq!(validate_repo("fork/GGClient").unwrap(), "fork/GGClient");
    for bad in [
        "",
        "noslash",
        "owner/",
        "/name",
        "a/b/c",
        "own er/name",
        "../x",
    ] {
        assert!(validate_repo(bad).is_err(), "repo {bad:?} must be rejected");
    }
    assert!(UpdateSource::github(Some("owner/repo"), Some("token")).is_ok());
    assert!(UpdateSource::github(None, None).is_ok());
    assert!(UpdateSource::github(None, Some("bad token")).is_err());
}

#[tokio::test]
async fn custom_manifest_check_stages_verified_exe_and_skips_when_not_newer() {
    let exe_bytes = b"new agent executable bytes".to_vec();
    let digest = sha256_hex(&exe_bytes);
    let version_holder = Arc::new(Mutex::new("0.3.0".to_string()));
    let version_for_responder = Arc::clone(&version_holder);
    let exe_for_responder = exe_bytes.clone();
    let digest_for_responder = digest.clone();
    let server = StubServer::start(Box::new(move |req, addr| {
        if req.path == "/manifest.json" {
            let version = version_for_responder.lock().unwrap().clone();
            StubResponse::json(format!(
                r#"{{"version":"{version}","exe_url":"http://{addr}/download/exe","sha256":"{digest_for_responder}"}}"#
            ))
        } else if req.path == "/download/exe" {
            StubResponse::ok(exe_for_responder.clone())
        } else {
            StubResponse {
                status: 404,
                headers: vec![],
                body: b"not found".to_vec(),
                chunked: false,
                declared_content_length: None,
            }
        }
    }));
    let state = tempdir().unwrap();
    let client = UpdateClient::new(
        UpdateSource::custom(&format!("{}/manifest.json", server.base_url())).unwrap(),
    )
    .unwrap();
    let current = Version::parse("0.2.0").unwrap();
    let report = client.check_and_stage(&current, state.path()).await;

    assert_eq!(report.current_version, "0.2.0");
    assert_eq!(report.latest_version.as_deref(), Some("0.3.0"));
    assert!(report.update_available);
    assert_eq!(report.source, "custom_manifest");
    assert_eq!(report.error, None);
    let staged = report.staged_path.expect("staged path");
    let expected_path = state
        .path()
        .join("updates")
        .join("0.3.0")
        .join("ggclient-agent.new.exe");
    assert_eq!(Path::new(&staged), expected_path.as_path());
    assert_eq!(std::fs::read(&expected_path).unwrap(), exe_bytes);
    assert!(!state
        .path()
        .join("updates/0.3.0/ggclient-agent.new.exe.part")
        .exists());
    assert_eq!(server.captured.lock().unwrap().len(), 2);

    // Equal or older manifest versions must not download the executable.
    *version_holder.lock().unwrap() = "0.2.0".into();
    let state2 = tempdir().unwrap();
    let report_equal = client.check_and_stage(&current, state2.path()).await;
    assert!(!report_equal.update_available);
    assert_eq!(report_equal.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(report_equal.staged_path, None);
    assert_eq!(report_equal.error, None);
    assert_eq!(server.captured.lock().unwrap().len(), 3);
    assert!(!state2.path().join("updates").exists());

    *version_holder.lock().unwrap() = "0.1.9".into();
    let state3 = tempdir().unwrap();
    let report_old = client.check_and_stage(&current, state3.path()).await;
    assert!(!report_old.update_available);
    assert_eq!(report_old.latest_version.as_deref(), Some("0.1.9"));
    assert_eq!(report_old.staged_path, None);
    assert_eq!(report_old.error, None);
}

fn github_release_json(version: &str, addr: &str, include_sha: bool) -> String {
    let mut assets = vec![format!(
        r#"{{"name":"ggclient-agent.exe","url":"http://{addr}/assets/exe","size":42}}"#
    )];
    if include_sha {
        assets.push(format!(
            r#"{{"name":"ggclient-agent.exe.sha256","url":"http://{addr}/assets/sha","size":128}}"#
        ));
    }
    format!(
        r#"{{"tag_name":"v{version}","draft":false,"prerelease":false,"assets":[{}]}}"#,
        assets.join(",")
    )
}

#[derive(Clone)]
struct SharedWriter(Arc<Mutex<Vec<u8>>>);

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedWriter {
    type Writer = SharedWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn github_release_check_uses_token_on_api_and_asset_requests_and_never_logs_it() {
    let token = "ghp_super_secret_token_value_0123456789";
    let exe_bytes = b"github release agent binary".to_vec();
    let digest = sha256_hex(&exe_bytes);
    let exe_for_responder = exe_bytes.clone();
    let resp_exe = StubResponse::ok(exe_for_responder);
    let server = StubServer::start(Box::new(move |req, addr| match req.path.as_str() {
        "/repos/fork/GGClient/releases/latest" => {
            StubResponse::json(github_release_json("0.3.0", addr, true))
        }
        "/assets/sha" => StubResponse::ok(format!("{digest}  ggclient-agent.exe\n")),
        "/assets/exe" => resp_exe.clone(),
        _ => StubResponse {
            status: 404,
            headers: vec![],
            body: b"missing".to_vec(),
            chunked: false,
            declared_content_length: None,
        },
    }));

    let logs = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(SharedWriter(Arc::clone(&logs)))
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).expect("set tracing subscriber");

    let source = UpdateSource::github_with_base(
        Some("fork/GGClient"),
        Some(token),
        url::Url::parse(&server.base_url()).unwrap(),
    )
    .unwrap();
    let client = UpdateClient::new(source).unwrap();
    let debug_source = format!("{:?}", client);
    assert!(!debug_source.contains(token));
    assert!(!debug_source.contains("fork/GGClient"));

    let state = tempdir().unwrap();
    let current = Version::parse("0.2.0").unwrap();
    let report = client.check_and_stage(&current, state.path()).await;
    assert!(report.update_available, "error: {:?}", report.error);
    assert_eq!(report.latest_version.as_deref(), Some("0.3.0"));
    assert_eq!(report.source, "github_release");
    assert_eq!(report.error, None);
    let staged = report.staged_path.clone().unwrap();
    assert_eq!(std::fs::read(staged).unwrap(), exe_bytes);

    let captured = server.captured.lock().unwrap();
    assert_eq!(captured.len(), 3);
    assert_eq!(captured[0].method, "GET");
    assert_eq!(captured[0].path, "/repos/fork/GGClient/releases/latest");
    assert_eq!(
        captured[0].headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {token}").as_str())
    );
    assert_eq!(
        captured[0].headers.get("accept").map(String::as_str),
        Some("application/vnd.github+json")
    );
    for index in [1usize, 2] {
        assert_eq!(
            captured[index]
                .headers
                .get("authorization")
                .map(String::as_str),
            Some(format!("Bearer {token}").as_str()),
            "missing auth on request {}",
            captured[index].path
        );
        assert_eq!(
            captured[index].headers.get("accept").map(String::as_str),
            Some("application/octet-stream")
        );
    }
    assert_eq!(captured[1].path, "/assets/sha");
    assert_eq!(captured[2].path, "/assets/exe");
    drop(captured);

    let serialized_report = serde_json::to_string(&report).unwrap();
    let log_text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    assert!(!serialized_report.contains(token));
    assert!(
        !log_text.contains(token),
        "token leaked into logs: {log_text}"
    );
    assert!(
        !log_text.contains("fork/GGClient"),
        "repo leaked into logs: {log_text}"
    );
    assert!(
        log_text.contains("update.staged"),
        "expected structured log: {log_text}"
    );
}

#[tokio::test]
async fn github_missing_sha_asset_means_no_update() {
    let server = StubServer::start(Box::new(move |req, addr| match req.path.as_str() {
        "/repos/GGDesk/GGClient/releases/latest" => {
            StubResponse::json(github_release_json("0.5.0", addr, false))
        }
        _ => StubResponse {
            status: 404,
            headers: vec![],
            body: b"missing".to_vec(),
            chunked: false,
            declared_content_length: None,
        },
    }));
    let source =
        UpdateSource::github_with_base(None, None, url::Url::parse(&server.base_url()).unwrap())
            .unwrap();
    let client = UpdateClient::new(source).unwrap();
    let state = tempdir().unwrap();
    let report = client
        .check_and_stage(&Version::parse("0.2.0").unwrap(), state.path())
        .await;
    assert_eq!(report.latest_version.as_deref(), Some("0.5.0"));
    assert!(!report.update_available);
    assert_eq!(report.staged_path, None);
    assert!(report
        .error
        .as_deref()
        .is_some_and(|e| e.contains(SHA256_ASSET_NAME)));
    let captured = server.captured.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "missing sha must stop before exe download"
    );
    assert_eq!(captured[0].path, "/repos/GGDesk/GGClient/releases/latest");
    assert!(!state.path().join("updates").exists());
    drop(captured);

    let release: GitHubRelease =
        serde_json::from_str(&github_release_json("0.5.0", &server.addr, false)).unwrap();
    match select_github_release(release).unwrap() {
        GitHubSelection::Ignore { version, reason } => {
            assert_eq!(version.to_string(), "0.5.0");
            assert!(reason.contains(SHA256_ASSET_NAME));
        }
        other => panic!("expected ignore, got {other:?}"),
    }
}

#[tokio::test]
async fn checksum_mismatch_is_rejected_before_staging() {
    let expected_digest = sha256_hex(b"expected executable");
    let server = StubServer::start(Box::new(move |req, addr| {
        if req.path == "/manifest.json" {
            StubResponse::json(format!(
                r#"{{"version":"0.3.0","exe_url":"http://{addr}/exe","sha256":"{expected_digest}"}}"#
            ))
        } else if req.path == "/exe" {
            StubResponse::ok(b"different executable bytes".to_vec())
        } else {
            StubResponse {
                status: 404,
                headers: vec![],
                body: vec![],
                chunked: false,
                declared_content_length: None,
            }
        }
    }));
    let state = tempdir().unwrap();
    let client = UpdateClient::new(
        UpdateSource::custom(&format!("{}/manifest.json", server.base_url())).unwrap(),
    )
    .unwrap();
    let report = client
        .check_and_stage(&Version::parse("0.2.0").unwrap(), state.path())
        .await;
    assert!(report.update_available);
    assert_eq!(report.latest_version.as_deref(), Some("0.3.0"));
    assert_eq!(report.staged_path, None);
    assert!(report
        .error
        .as_deref()
        .is_some_and(|e| e.contains("checksum mismatch")));
    let staged = state.path().join("updates/0.3.0/ggclient-agent.new.exe");
    let part = state
        .path()
        .join("updates/0.3.0/ggclient-agent.new.exe.part");
    assert!(!staged.exists());
    assert!(!part.exists());
}

#[tokio::test]
async fn oversize_download_is_rejected_by_content_length_and_streaming_cap() {
    assert_eq!(MAX_DOWNLOAD_BYTES, 100 * 1024 * 1024);
    let digest = sha256_hex(b"tiny");
    let server = StubServer::start(Box::new(move |req, addr| {
        if req.path == "/manifest.json" {
            StubResponse::json(format!(
                r#"{{"version":"0.3.0","exe_url":"http://{addr}/exe","sha256":"{digest}"}}"#
            ))
        } else if req.path == "/exe" {
            StubResponse {
                status: 200,
                headers: vec![],
                body: b"tiny".to_vec(),
                chunked: false,
                declared_content_length: Some(MAX_DOWNLOAD_BYTES + 1),
            }
        } else {
            StubResponse {
                status: 404,
                headers: vec![],
                body: vec![],
                chunked: false,
                declared_content_length: None,
            }
        }
    }));
    let state = tempdir().unwrap();
    let client = UpdateClient::new(
        UpdateSource::custom(&format!("{}/manifest.json", server.base_url())).unwrap(),
    )
    .unwrap();
    let report = client
        .check_and_stage(&Version::parse("0.2.0").unwrap(), state.path())
        .await;
    assert_eq!(report.staged_path, None);
    assert!(report
        .error
        .as_deref()
        .is_some_and(|e| e.contains("maximum size of 104857600 bytes")));
    assert!(!state
        .path()
        .join("updates/0.3.0/ggclient-agent.new.exe")
        .exists());

    let digest2 = sha256_hex(b"12345678");
    let server2 = StubServer::start(Box::new(move |req, addr| {
        if req.path == "/manifest.json" {
            StubResponse::json(format!(
                r#"{{"version":"0.4.0","exe_url":"http://{addr}/exe","sha256":"{digest2}"}}"#
            ))
        } else if req.path == "/exe" {
            let mut resp = StubResponse::ok(b"12345678".to_vec());
            resp.chunked = true;
            resp
        } else {
            StubResponse {
                status: 404,
                headers: vec![],
                body: vec![],
                chunked: false,
                declared_content_length: None,
            }
        }
    }));
    let state2 = tempdir().unwrap();
    let small_client = UpdateClient::with_limit(
        UpdateSource::custom(&format!("{}/manifest.json", server2.base_url())).unwrap(),
        4,
    )
    .unwrap();
    let report2 = small_client
        .check_and_stage(&Version::parse("0.2.0").unwrap(), state2.path())
        .await;
    assert_eq!(report2.staged_path, None);
    assert!(report2
        .error
        .as_deref()
        .is_some_and(|e| e.contains("maximum size of 4 bytes")));
    assert!(!state2
        .path()
        .join("updates/0.4.0/ggclient-agent.new.exe")
        .exists());
    assert!(!state2
        .path()
        .join("updates/0.4.0/ggclient-agent.new.exe.part")
        .exists());
}

#[test]
fn swap_exe_success_and_rollback_on_rename_failure() {
    let dir = tempdir().unwrap();
    let current = dir.path().join("ggclient-agent.exe");
    let staged_dir = dir.path().join("updates/0.3.0");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let staged = staged_dir.join("ggclient-agent.new.exe");
    std::fs::write(&current, b"old-binary").unwrap();
    std::fs::write(&staged, b"new-binary").unwrap();
    let current_version = Version::parse("0.2.0").unwrap();

    let receipt = swap_exe(&current, &staged, &current_version).unwrap();
    assert_eq!(std::fs::read(&current).unwrap(), b"new-binary");
    let old_path = dir.path().join("ggclient-agent.old-0.2.0");
    assert_eq!(receipt.old_exe, old_path);
    assert_eq!(std::fs::read(&old_path).unwrap(), b"old-binary");
    assert!(!staged.exists());

    // Rollback on second rename failure: inject a portable rename that fails
    // when placing the staged file (the second rename) after the current
    // executable was already renamed aside. This works on every platform.
    let dir2 = tempdir().unwrap();
    let current2 = dir2.path().join("ggclient-agent.exe");
    let locked_dir = dir2.path().join("updates/0.3.0");
    std::fs::create_dir_all(&locked_dir).unwrap();
    let staged2 = locked_dir.join("ggclient-agent.new.exe");
    std::fs::write(&current2, b"old-binary").unwrap();
    std::fs::write(&staged2, b"new-binary").unwrap();
    let rename_calls = AtomicUsize::new(0);
    let result = swap_exe_with_rename(&current2, &staged2, &current_version, |from, to| {
        let call = rename_calls.fetch_add(1, Ordering::SeqCst);
        if call == 1 {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected rename failure",
            ))
        } else {
            std::fs::rename(from, to)
        }
    });
    assert_eq!(rename_calls.load(Ordering::SeqCst), 3);
    assert!(
        matches!(result, Err(UpdateError::Swap(ref message)) if message.contains("rolled back")),
        "got {result:?}"
    );
    assert_eq!(std::fs::read(&current2).unwrap(), b"old-binary");
    assert!(!dir2.path().join("ggclient-agent.old-0.2.0").exists());
    assert!(staged2.exists());
    assert_eq!(std::fs::read(&staged2).unwrap(), b"new-binary");
}

struct FlakyRestarter {
    calls: AtomicUsize,
}

#[async_trait]
impl ServiceRestarter for FlakyRestarter {
    async fn restart(&self) -> Result<(), String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            Err("synthetic restart failure".into())
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn apply_rolls_back_and_restarts_previous_version_on_failure() {
    let dir = tempdir().unwrap();
    let current = dir.path().join("ggclient-agent.exe");
    let staged_dir = dir.path().join("updates/0.3.0");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let staged = staged_dir.join("ggclient-agent.new.exe");
    std::fs::write(&current, b"old-binary").unwrap();
    std::fs::write(&staged, b"new-binary").unwrap();
    let version = Version::parse("0.2.0").unwrap();
    let restarter = FlakyRestarter {
        calls: AtomicUsize::new(0),
    };
    let err = apply_staged_update(&staged, &current, &version, &restarter)
        .await
        .unwrap_err();
    assert!(matches!(err, UpdateError::Restart(_)), "got {err:?}");
    assert_eq!(restarter.calls.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&current).unwrap(), b"old-binary");
    assert_eq!(std::fs::read(&staged).unwrap(), b"new-binary");
    assert!(!dir.path().join("ggclient-agent.old-0.2.0").exists());
}

struct FailingHandoffRestarter {
    restart_calls: AtomicUsize,
}

#[async_trait]
impl ServiceRestarter for FailingHandoffRestarter {
    async fn restart(&self) -> Result<(), String> {
        self.restart_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn handoff(&self, _receipt: &SwapReceipt) -> Option<Result<(), String>> {
        Some(Err("synthetic detached helper spawn failure".into()))
    }
}

#[tokio::test]
async fn apply_handoff_failure_rolls_back_without_in_process_restart() {
    let dir = tempdir().unwrap();
    let current = dir.path().join("ggclient-agent.exe");
    let staged_dir = dir.path().join("updates/0.3.0");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let staged = staged_dir.join("ggclient-agent.new.exe");
    std::fs::write(&current, b"old-binary").unwrap();
    std::fs::write(&staged, b"new-binary").unwrap();
    let version = Version::parse("0.2.0").unwrap();
    let restarter = FailingHandoffRestarter {
        restart_calls: AtomicUsize::new(0),
    };
    let err = apply_staged_update(&staged, &current, &version, &restarter)
        .await
        .unwrap_err();
    assert!(matches!(err, UpdateError::Restart(_)), "got {err:?}");
    assert_eq!(restarter.restart_calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&current).unwrap(), b"old-binary");
    assert_eq!(std::fs::read(&staged).unwrap(), b"new-binary");
    assert!(!dir.path().join("ggclient-agent.old-0.2.0").exists());
}

#[test]
fn report_serializes_exact_required_keys() {
    let report = UpdateCheckReport::default_shape();
    let value = serde_json::to_value(report).unwrap();
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec![
            "current_version",
            "error",
            "latest_version",
            "source",
            "staged_path",
            "update_available"
        ]
    );
    assert!(value["latest_version"].is_null());
    assert!(value["staged_path"].is_null());
    assert!(value["error"].is_null());
    assert_eq!(value["update_available"], false);
}

trait ReportShape {
    fn default_shape() -> Self;
}

impl ReportShape for UpdateCheckReport {
    fn default_shape() -> Self {
        Self {
            current_version: "0.2.0".into(),
            latest_version: None,
            update_available: false,
            source: "custom_manifest".into(),
            staged_path: None,
            error: None,
        }
    }
}
