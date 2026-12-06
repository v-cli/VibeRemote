//! Explicit release discovery only. Published tags are not install authority.
use semver::Version;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use ureq::Agent;
use viberemote_core::error::{Error, ErrorCode, Result};

const RELEASES: &str = "https://api.github.com/repos/v-cli/VibeRemote/releases";
const PAGE_SIZE: usize = 30;
const MAX_PAGES: usize = 10;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const BUDGET: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

impl Release {
    fn version(self, stable: bool) -> Option<Version> {
        if self.draft || (stable && self.prerelease) {
            return None;
        }
        let version = Version::parse(self.tag_name.strip_prefix('v')?).ok()?;
        (!stable || version.pre.is_empty()).then_some(version)
    }
}

fn transport_error(error: ureq::Error) -> Error {
    match error {
        ureq::Error::Timeout(_) => Error::new(
            ErrorCode::UpdateUnavailable,
            "Official release check timed out",
        ),
        ureq::Error::BodyExceedsLimit(_) => Error::new(
            ErrorCode::UpdateCheckFailed,
            "Release metadata exceeded size limit",
        ),
        _ => Error::new(
            ErrorCode::UpdateUnavailable,
            "Could not read official release metadata",
        ),
    }
}

// Only test fixtures supply a different endpoint. The CLI has no source override.
fn discover(current: &Version, endpoint: &str) -> Result<Option<Version>> {
    let deadline = Instant::now() + BUDGET;
    let agent: Agent = Agent::config_builder()
        .user_agent(concat!("vr/", env!("CARGO_PKG_VERSION")))
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(3)))
        .build()
        .into();
    let mut latest: Option<Version> = None;
    for page in 1..=MAX_PAGES {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::new(
                ErrorCode::UpdateUnavailable,
                "Official release check timed out",
            ));
        }
        let mut response = agent
            .get(format!("{endpoint}?per_page={PAGE_SIZE}&page={page}"))
            .header("Accept", "application/vnd.github+json")
            .config()
            .timeout_global(Some(left))
            .build()
            .call()
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        if status != 200 {
            let code = if matches!(status, 403 | 408 | 429 | 500..=599) {
                ErrorCode::UpdateUnavailable
            } else {
                ErrorCode::UpdateCheckFailed
            };
            return Err(Error::new(
                code,
                format!("Official release service returned HTTP {status}"),
            ));
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BYTES)
            .read_to_vec()
            .map_err(transport_error)?;
        let releases: Vec<Release> = serde_json::from_slice(&body)
            .map_err(|_| Error::new(ErrorCode::UpdateCheckFailed, "Invalid release metadata"))?;
        if releases.len() > PAGE_SIZE {
            return Err(Error::new(
                ErrorCode::UpdateCheckFailed,
                "Invalid release page length",
            ));
        }
        let done = releases.len() < PAGE_SIZE;
        for version in releases
            .into_iter()
            .filter_map(|release| release.version(current.pre.is_empty()))
        {
            if latest
                .as_ref()
                .is_none_or(|old| version.cmp_precedence(old).is_gt())
            {
                latest = Some(version);
            }
        }
        if done {
            return Ok(latest);
        }
    }
    Err(Error::new(
        ErrorCode::UpdateCheckFailed,
        "Release listing exceeds scan limit; latest version unknown",
    ))
}

#[derive(Serialize)]
pub(super) struct CheckReport {
    current: String,
    latest: Option<String>,
    channel: &'static str,
    source: &'static str,
    status: &'static str,
    installed: bool,
}

fn report(current: &Version, latest: Option<&Version>) -> CheckReport {
    let status = match latest {
        Some(version) if version.cmp_precedence(current).is_gt() => "updateAvailable",
        Some(_) => "upToDate",
        None => "noEligibleRelease",
    };
    CheckReport {
        current: current.to_string(),
        latest: latest.map(ToString::to_string),
        channel: if current.pre.is_empty() {
            "stable"
        } else {
            "preview"
        },
        source: "github",
        status,
        installed: false,
    }
}

pub(super) fn check() -> Result<CheckReport> {
    let current = Version::parse(crate::protocol::TOOL_VERSION).expect("Cargo package SemVer");
    let latest = discover(&current, RELEASES)?;
    Ok(report(&current, latest.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn fixture(version: &str, replies: Vec<(u16, String)>) -> Result<Value> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/releases", listener.local_addr().unwrap());
        // A missing or unexpected request must fail, not hang CI in accept().
        listener.set_nonblocking(true).unwrap();
        let server_endpoint = endpoint.clone();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + BUDGET + Duration::from_secs(2);
            for (i, (status, body)) in replies.into_iter().enumerate() {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => panic!("missing fixture request: {e}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(BUDGET)).unwrap();
                stream.set_write_timeout(Some(BUDGET)).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(
                    line.trim(),
                    format!("GET /releases?per_page={PAGE_SIZE}&page={} HTTP/1.1", i + 1)
                );
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
                    assert!(!line.to_ascii_lowercase().starts_with("cookie:"));
                }
                write!(stream, "HTTP/1.1 {status} Fixture\r\nLocation: {server_endpoint}/forbidden\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
                let _ = stream.write_all(body.as_bytes());
            }
            listener // Keep bound until discovery finishes, to detect redirects and extra requests.
        });
        let current = Version::parse(version).unwrap();
        let result = discover(&current, &endpoint);
        let listener = server.join().unwrap();
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
        result.map(|latest| serde_json::to_value(report(&current, latest.as_ref())).unwrap())
    }

    fn release(tag: &str, draft: bool, prerelease: bool) -> Value {
        json!({"tag_name":tag,"draft":draft,"prerelease":prerelease,
            "assets":[{"browser_download_url":"http://127.0.0.1:1/forbidden"}]})
    }

    #[test]
    fn stable_ignores_drafts_and_both_preview_markers() {
        let full = vec![release("v99.0.0", true, false); PAGE_SIZE];
        let last = [
            release("v2.0.0-alpha.1", false, false),
            release("v3.0.0", false, true),
            release("4.0.0", false, false),
            release("vnot-semver", false, false),
            release("v1.0.0+other-build", false, false),
        ];
        let report = fixture(
            "1.0.0+local",
            vec![
                (200, json!(full).to_string()),
                (200, json!(last).to_string()),
            ],
        )
        .unwrap();
        assert_eq!(report["latest"], "1.0.0+other-build");
        assert_eq!(report["status"], "upToDate");
        assert_eq!(report["channel"], "stable");
    }

    #[test]
    fn preview_uses_semver_order_and_accepts_the_final_release() {
        let mut rows = vec![
            release("v1.0.0-alpha.10", false, true),
            release("v1.0.0-alpha.9", false, true),
        ];
        let preview = fixture("1.0.0-alpha.9", vec![(200, json!(rows).to_string())]).unwrap();
        assert_eq!(preview["latest"], "1.0.0-alpha.10");
        assert_eq!(preview["status"], "updateAvailable");
        assert_eq!(preview["channel"], "preview");
        assert_eq!(preview["installed"], false);
        rows.push(release("v1.0.0", false, false));
        let final_release =
            fixture("1.0.0-alpha.10", vec![(200, json!(rows).to_string())]).unwrap();
        assert_eq!(final_release["latest"], "1.0.0");
        assert_eq!(final_release["status"], "updateAvailable");
        let newer_local = fixture("1.0.1", vec![(200, json!(rows).to_string())]).unwrap();
        assert_eq!(newer_local["status"], "upToDate");
    }

    #[test]
    fn empty_channel_has_the_same_pretty_shape_as_acf() {
        let report = report(&Version::parse("1.0.0").unwrap(), None);
        assert_eq!(
            serde_json::to_string_pretty(&report).unwrap(),
            r#"{
  "current": "1.0.0",
  "latest": null,
  "channel": "stable",
  "source": "github",
  "status": "noEligibleRelease",
  "installed": false
}"#
        );
    }

    #[test]
    fn empty_errors_and_limits() {
        let empty = fixture("1.0.0", vec![(200, "[]".into())]).unwrap();
        assert!(empty["latest"].is_null());
        assert_eq!(empty["status"], "noEligibleRelease");
        for (status, body, code) in [
            (429, "private response".into(), ErrorCode::UpdateUnavailable),
            (302, String::new(), ErrorCode::UpdateCheckFailed),
            (200, "[{}]".into(), ErrorCode::UpdateCheckFailed),
            (
                200,
                " ".repeat(MAX_BYTES as usize + 1),
                ErrorCode::UpdateCheckFailed,
            ),
        ] {
            let error = fixture("1.0.0", vec![(status, body)]).unwrap_err();
            assert_eq!(error.code, code);
            assert_eq!(error.retryable, code == ErrorCode::UpdateUnavailable);
            assert!(!error.message.contains("private response"));
        }
        let full = json!(vec![release("v1.0.1", false, false); PAGE_SIZE]).to_string();
        let error = fixture("1.0.0", vec![(200, full); MAX_PAGES]).unwrap_err();
        assert_eq!(error.code, ErrorCode::UpdateCheckFailed);
    }
}
