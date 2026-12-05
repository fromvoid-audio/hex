//! Injectable report intake transport and `/usr/bin/curl` implementation.
//!
//! `CurlTransport` passes the authorization header strictly over stdin via
//! `--config -` and writes the JSON request body to a private `0600` temp file,
//! never exposing bearer tokens in `argv`, environment variables, or logs.

use crate::{
    config::IntakeConfig,
    model::{IntakeReceipt, IntakeResponseEnvelope, ReportEnvelope},
};
use std::{
    fmt,
    io::{self, Read, Write},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
};

const DEFAULT_TIMEOUT_SECS: u64 = 15;
const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 5;
const DEFAULT_CURL_PATH: &str = "/usr/bin/curl";
const MAX_CURL_STDOUT_BYTES: usize = 256 * 1024;
const MAX_CURL_STDERR_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    PayloadTooLarge(String),
    Network(String),
    HttpStatus { status: u16, body: String },
    InvalidResponse(String),
    Io(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge(msg) => write!(f, "{msg}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::HttpStatus { status, body } => {
                if body.is_empty() {
                    write!(f, "pulse intake returned http {status}")
                } else {
                    write!(f, "pulse intake returned http {status}: {body}")
                }
            }
            Self::InvalidResponse(msg) => write!(f, "invalid pulse intake response: {msg}"),
            Self::Io(msg) => write!(f, "transport io error: {msg}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// A successful submission acknowledges the exact request and project in the envelope.
pub trait ReportTransport: Send + Sync {
    fn submit(&self, envelope: &ReportEnvelope) -> Result<IntakeReceipt, TransportError>;
}

/// Production transport backed by macOS/Unix `/usr/bin/curl` using `--config -` on stdin.
#[derive(Clone, Debug)]
pub struct CurlTransport {
    config: IntakeConfig,
    curl_path: PathBuf,
    timeout_secs: u64,
}

impl CurlTransport {
    pub fn new(config: IntakeConfig) -> Self {
        Self {
            config,
            curl_path: PathBuf::from(DEFAULT_CURL_PATH),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }

    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs.max(1);
        self
    }

    pub fn with_curl_path(mut self, path: PathBuf) -> Self {
        self.curl_path = path;
        self
    }
}

fn write_body_file(bytes: &[u8]) -> io::Result<tempfile::TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("hex-report-body-")
        .suffix(".json")
        .tempfile()?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(file.into_temp_path())
}

fn escape_curl_config_value(value: &str) -> Result<String, TransportError> {
    if value.chars().any(char::is_control) {
        return Err(TransportError::Io(
            "curl config value contains forbidden control characters".into(),
        ));
    }
    Ok(value.replace('\\', "\\\\").replace('"', "\\\""))
}

enum BoundedRead {
    Complete(Vec<u8>),
    Exceeded,
}

fn read_bounded_pipe<R: Read>(pipe: Option<R>, max_bytes: usize) -> io::Result<BoundedRead> {
    let Some(mut reader) = pipe else {
        return Ok(BoundedRead::Complete(Vec::new()));
    };
    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    reader.by_ref().take(limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Ok(BoundedRead::Exceeded);
    }
    Ok(BoundedRead::Complete(buf))
}

struct ChildReapGuard(Option<Child>);

impl ChildReapGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> Option<&mut Child> {
        self.0.as_mut()
    }

    fn kill_only(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
        }
    }

    fn wait(mut self) -> io::Result<ExitStatus> {
        match self.0.take() {
            Some(mut child) => child.wait(),
            None => Err(io::Error::other("child process already reaped")),
        }
    }
}

impl Drop for ChildReapGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl ReportTransport for CurlTransport {
    fn submit(&self, envelope: &ReportEnvelope) -> Result<IntakeReceipt, TransportError> {
        let body_bytes = envelope
            .to_wire_json()
            .map_err(TransportError::PayloadTooLarge)?;
        let body_file =
            write_body_file(&body_bytes).map_err(|error| TransportError::Io(error.to_string()))?;
        let body_path_str = body_file
            .to_str()
            .ok_or_else(|| TransportError::Io("temp body path is not valid utf-8".into()))?;

        let endpoint = self.config.endpoint_url();
        let escaped_endpoint = escape_curl_config_value(&endpoint)?;
        let escaped_token = escape_curl_config_value(self.config.token())?;
        let escaped_body_path = escape_curl_config_value(body_path_str)?;
        let connect_timeout = self.timeout_secs.min(DEFAULT_CONNECT_TIMEOUT_SECS);
        let curl_config = format!(
            "silent\n\
             show-error\n\
             max-time = {}\n\
             connect-timeout = {}\n\
             request = \"POST\"\n\
             url = \"{}\"\n\
             header = \"Content-Type: application/json\"\n\
             header = \"Accept: application/json\"\n\
             header = \"Authorization: Bearer {}\"\n\
             data-binary = \"@{}\"\n\
             write-out = \"\\n%{{http_code}}\"\n",
            self.timeout_secs, connect_timeout, escaped_endpoint, escaped_token, escaped_body_path,
        );

        let child = Command::new(&self.curl_path)
            .args(["--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| TransportError::Io(format!("could not spawn curl: {error}")))?;
        let mut guard = ChildReapGuard::new(child);

        if let Some(mut stdin) = guard.child_mut().and_then(|c| c.stdin.take()) {
            stdin.write_all(curl_config.as_bytes()).map_err(|error| {
                TransportError::Io(format!("could not write curl config: {error}"))
            })?;
        }

        let stdout_pipe = guard.child_mut().and_then(|c| c.stdout.take());
        let stderr_pipe = guard.child_mut().and_then(|c| c.stderr.take());
        let (stdout_res, stderr_res) = std::thread::scope(|scope| {
            let stderr_handle =
                scope.spawn(move || read_bounded_pipe(stderr_pipe, MAX_CURL_STDERR_BYTES));
            let stdout_res = read_bounded_pipe(stdout_pipe, MAX_CURL_STDOUT_BYTES);
            if matches!(&stdout_res, Ok(BoundedRead::Exceeded) | Err(_)) {
                guard.kill_only();
            }
            let stderr_res = stderr_handle
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("curl stderr reader thread panicked")));
            (stdout_res, stderr_res)
        });

        let stdout_bytes = match stdout_res
            .map_err(|error| TransportError::Io(format!("could not read curl stdout: {error}")))?
        {
            BoundedRead::Complete(bytes) => bytes,
            BoundedRead::Exceeded => {
                return Err(TransportError::InvalidResponse(
                    "curl response exceeded 256 KiB size limit".into(),
                ));
            }
        };
        let stderr_bytes = match stderr_res
            .map_err(|error| TransportError::Io(format!("could not read curl stderr: {error}")))?
        {
            BoundedRead::Complete(bytes) => bytes,
            BoundedRead::Exceeded => {
                return Err(TransportError::Network(
                    "curl stderr exceeded 16 KiB size limit".into(),
                ));
            }
        };

        let status_exit = guard
            .wait()
            .map_err(|error| TransportError::Io(format!("could not await curl: {error}")))?;

        if !status_exit.success() {
            let stderr = String::from_utf8_lossy(&stderr_bytes);
            let sanitized = stderr
                .replace(self.config.token(), "[redacted]")
                .trim()
                .chars()
                .take(256)
                .collect::<String>();
            return Err(TransportError::Network(if sanitized.is_empty() {
                format!("curl exited with {status_exit}")
            } else {
                sanitized
            }));
        }

        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let (body_part, status_part) = stdout
            .rsplit_once('\n')
            .ok_or_else(|| TransportError::InvalidResponse("missing http status trailer".into()))?;
        let status: u16 = status_part
            .trim()
            .parse()
            .map_err(|_| TransportError::InvalidResponse("malformed http status code".into()))?;

        if status != 200 && status != 201 {
            let snippet = body_part
                .replace(self.config.token(), "[redacted]")
                .trim()
                .chars()
                .take(256)
                .collect();
            return Err(TransportError::HttpStatus {
                status,
                body: snippet,
            });
        }

        let parsed: IntakeResponseEnvelope = serde_json::from_str(body_part).map_err(|error| {
            TransportError::InvalidResponse(format!("could not parse receipt json: {error}"))
        })?;
        if parsed.data.request_id != envelope.request_id
            || parsed.data.project_id != envelope.project_id
        {
            return Err(TransportError::InvalidResponse(
                "receipt does not match the submitted report".into(),
            ));
        }
        Ok(parsed.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AudioRuntimeSnapshot, ReportKind, RuntimeSnapshot};
    use std::{
        io::{BufRead, BufReader, Read},
        net::TcpListener,
        thread,
    };

    #[cfg(unix)]
    #[test]
    fn temporary_report_body_is_removed_after_a_partial_write() {
        const CHILD: &str = "HEX_TEST_REPORT_BODY_SIZE_LIMIT";
        if std::env::var_os(CHILD).is_some() {
            use std::os::unix::fs::PermissionsExt;
            let body = write_body_file(b"ok").unwrap();
            assert_eq!(std::fs::read(&body).unwrap(), b"ok");
            assert_eq!(
                std::fs::metadata(&body).unwrap().permissions().mode() & 0o077,
                0
            );
            drop(body);
            assert_eq!(
                write_body_file(&[b'x'; 8192]).unwrap_err().kind(),
                io::ErrorKind::FileTooLarge
            );
            return;
        }
        let directory = crate::test_temp::TestTempDir::new("hex-report-body-failure");
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                "ulimit -f 1 && trap '' XFSZ && exec \"$@\"",
                "hex-test",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "transport::tests::temporary_report_body_is_removed_after_a_partial_write",
            ])
            .env(CHILD, "1")
            .env("TMPDIR", directory.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    struct CapturedRequest {
        request_line: String,
        auth_header: Option<String>,
        body: String,
    }

    fn spawn_mock_server(
        status_line: &'static str,
        response_body: String,
    ) -> (String, thread::JoinHandle<CapturedRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut auth_header = None;
            let mut content_length = 0usize;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let trimmed = header.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((name, value)) = trimmed.split_once(':') {
                    if name.eq_ignore_ascii_case("authorization") {
                        auth_header = Some(value.trim().to_owned());
                    } else if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body_buf = vec![0u8; content_length];
            reader.read_exact(&mut body_buf).unwrap();
            let body = String::from_utf8(body_buf).unwrap();

            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                response_body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();

            CapturedRequest {
                request_line: request_line.trim().to_owned(),
                auth_header,
                body,
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn sample_envelope() -> ReportEnvelope {
        ReportEnvelope::with_request_id(
            "33333333-3333-4333-8333-333333333333".into(),
            2,
            ReportKind::Bug,
            "reproducible crash on bounce".into(),
            RuntimeSnapshot {
                app_version: "0.1.0".into(),
                source_sha: "abc12345".into(),
                tree_state: "clean".into(),
                build_label: "0.1.0 · abc12345".into(),
                platform: "macos-aarch64".into(),
                reported_at_unix_nanos: 123456,
                view_mode: "arrangement".into(),
                status: "ready".into(),
                last_error: None,
                audio: AudioRuntimeSnapshot {
                    sample_rate: 48_000,
                    mode: "resident".into(),
                    ..Default::default()
                },
                loaded_plugins: vec![],
            },
            None,
        )
    }

    #[test]
    fn curl_transport_posts_envelope_with_bearer_header_via_stdin_config() {
        let response = r#"{"data":{"report_id":42,"project_id":2,"request_id":"33333333-3333-4333-8333-333333333333","status":"new","deduplicated":false}}"#.to_owned();
        let (base_url, server) = spawn_mock_server("201 Created", response);
        let cfg = IntakeConfig::new(base_url, 2, "plsr_unit_test_secret").unwrap();
        let transport = CurlTransport::new(cfg).with_timeout_secs(5);
        let env = sample_envelope();

        let receipt = transport.submit(&env).unwrap();
        assert_eq!(receipt.report_id, 42);
        assert_eq!(receipt.project_id, 2);
        assert_eq!(receipt.request_id, env.request_id);
        assert!(!receipt.deduplicated);

        let captured = server.join().unwrap();
        assert_eq!(captured.request_line, "POST /api/intake/reports HTTP/1.1");
        assert_eq!(
            captured.auth_header.as_deref(),
            Some("Bearer plsr_unit_test_secret")
        );
        let decoded: ReportEnvelope = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(decoded, env);
    }

    #[test]
    fn outbox_waits_for_a_receipt_matching_the_submitted_report() {
        let dir = crate::test_temp::TestTempDir::new("hex-report-ack");
        let outbox = crate::ReportOutbox::new(dir.path().to_owned());
        let envelope = sample_envelope();
        outbox.enqueue(&envelope).unwrap();

        for (request_id, project_id) in [
            ("11111111-1111-4111-8111-111111111111", envelope.project_id),
            (envelope.request_id.as_str(), envelope.project_id + 1),
            (envelope.request_id.as_str(), envelope.project_id),
        ] {
            let response = serde_json::json!({"data": {
                "report_id": 42, "project_id": project_id, "request_id": request_id,
                "status": "new", "deduplicated": true
            }});
            let (base_url, server) = spawn_mock_server("200 OK", response.to_string());
            let config = IntakeConfig::new(base_url, envelope.project_id, "test-token").unwrap();
            let result = outbox.flush_pending(&CurlTransport::new(config)).unwrap();
            server.join().unwrap();
            let pending = outbox.list_pending().unwrap();
            if request_id == envelope.request_id && project_id == envelope.project_id {
                assert!(pending.is_empty());
                assert_eq!(result.succeeded.len(), 1);
                assert!(result.succeeded[0].deduplicated);
            } else {
                assert!(result.succeeded.is_empty());
                assert_eq!(result.failed.len(), 1);
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].envelope, envelope);
            }
        }
    }

    #[test]
    fn curl_transport_surfaces_http_errors_without_leaking_token() {
        let (base_url, server) = spawn_mock_server(
            "401 Unauthorized",
            r#"{"error":"invalid token plsr_unit_test_secret"}"#.to_owned(),
        );
        let cfg = IntakeConfig::new(base_url, 2, "plsr_unit_test_secret").unwrap();
        let transport = CurlTransport::new(cfg).with_timeout_secs(5);
        let err = transport.submit(&sample_envelope()).unwrap_err();
        let _ = server.join().unwrap();
        match &err {
            TransportError::HttpStatus { status, body } => {
                assert_eq!(*status, 401);
                assert!(!body.contains("plsr_unit_test_secret"));
            }
            other => panic!("expected HttpStatus, got {other:?}"),
        }
        assert!(!err.to_string().contains("plsr_unit_test_secret"));
    }

    #[test]
    fn escape_curl_config_value_rejects_control_characters() {
        assert_eq!(
            escape_curl_config_value(r#"safe\path"quote"#).unwrap(),
            r#"safe\\path\"quote"#
        );
        for bad in ["line1\nurl = evil", "line1\rline2", "nul\0byte"] {
            assert!(
                matches!(escape_curl_config_value(bad), Err(TransportError::Io(_))),
                "expected control char rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn curl_transport_rejects_oversized_response_body() {
        let oversized = "x".repeat(MAX_CURL_STDOUT_BYTES + 1024);
        let (base_url, server) = spawn_mock_server("200 OK", oversized);
        let cfg = IntakeConfig::new(base_url, 2, "plsr_unit_test_secret").unwrap();
        let transport = CurlTransport::new(cfg).with_timeout_secs(5);
        let err = transport.submit(&sample_envelope()).unwrap_err();
        let _ = server.join();
        assert!(
            matches!(err, TransportError::InvalidResponse(ref msg) if msg.contains("256 KiB")),
            "expected oversized InvalidResponse, got {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn child_reap_guard_kills_and_reaps_child_on_drop() {
        let child = Command::new("/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        drop(ChildReapGuard::new(child));
        // If the child were still alive or an unreaped zombie, `kill -0 <pid>` would succeed.
        let status = Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(
            !status.success(),
            "child pid {pid} was not killed and reaped on guard drop"
        );
    }
}
