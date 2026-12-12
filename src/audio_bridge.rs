//! Session-only, authenticated loopback access to the optional audio scanner.
//!
//! This module does not start itself. The native UI must obtain explicit consent
//! and validate the scanner tools before calling `AudioBridge::start`.

use crate::waveform::{ScannerConfig, Waveform};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

pub const BRIDGE_PORT: u16 = 47653;
pub const COMPANION_SOURCE: &str = include_str!("../assets/waveform-companion.user.js");
const MAX_HEADER_BYTES: usize = 8192;
const MAX_BODY_BYTES: usize = 256;
const MAX_CACHE_ENTRIES: usize = 32;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";
type ScanTask = Arc<dyn Fn(&str, Arc<AtomicBool>) -> Result<Waveform, String> + Send + Sync>;

pub struct AudioBridge {
    port: u16,
    token: String,
    stopping: Arc<AtomicBool>,
    state: Arc<Mutex<BridgeState>>,
    server: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct BridgeState {
    cache: VecDeque<Waveform>,
    current: Option<ScanStatus>,
}

struct ScanStatus {
    video_id: String,
    phase: &'static str,
    error: Option<String>,
    cancelled: Arc<AtomicBool>,
}

struct ActiveJob {
    cancelled: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

#[derive(Debug, PartialEq)]
enum RequestError {
    Malformed,
    TooLarge,
    Timeout,
}

struct Reply {
    status: u16,
    body: Value,
    origin: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScanRequest {
    video_id: String,
}

impl AudioBridge {
    pub fn start(config: ScannerConfig) -> Result<Self, String> {
        config.validate().map_err(|error| error.to_string())?;
        let token = secure_token()?;
        let task: ScanTask = Arc::new(move |video_id, cancelled| {
            crate::waveform::scan(&config, video_id, cancelled).map_err(|error| error.to_string())
        });
        Self::start_on(BRIDGE_PORT, token, task)
    }

    fn start_on(port: u16, token: String, task: ScanTask) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|_| {
            "The local audio scanner port is unavailable. No bridge was started.".to_string()
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "The local audio scanner could not be started.".to_string())?;
        let port = listener
            .local_addr()
            .map_err(|_| "The local audio scanner could not be started.".to_string())?
            .port();
        let stopping = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(BridgeState::default()));
        let server_stop = stopping.clone();
        let server_state = state.clone();
        let server_token = token.clone();
        let server = thread::Builder::new()
            .name("audio-loopback".into())
            .spawn(move || {
                serve(
                    listener,
                    port,
                    server_token,
                    server_stop,
                    server_state,
                    task,
                )
            })
            .map_err(|_| "The local audio scanner could not be started.".to_string())?;
        Ok(Self {
            port,
            token,
            stopping,
            state,
            server: Some(server),
        })
    }

    /// Shown only by the native pairing UI. Never insert this value into a page,
    /// URL, log, executable argument or file.
    pub fn pairing_code(&self) -> String {
        format!("{}:{}", self.port, self.token)
    }

    pub fn status(&self) -> String {
        let Ok(state) = self.state.lock() else {
            return "Audio scanner unavailable".into();
        };
        match state.current.as_ref().map(|scan| scan.phase) {
            Some("scanning") => "Audio scanner enabled — scanning one video".into(),
            Some("cancelling") => "Audio scanner enabled — cancelling".into(),
            _ => "Audio scanner enabled for this app session".into(),
        }
    }

    pub fn stop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Ok(state) = self.state.lock()
            && let Some(scan) = &state.current
        {
            scan.cancelled.store(true, Ordering::Release);
        }
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        // Best-effort erasure of the owned secret; temporary UI/clipboard copies
        // remain the caller's responsibility.
        unsafe { self.token.as_bytes_mut().fill(0) };
    }
}

impl Drop for AudioBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn secure_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    // BCrypt's system-preferred provider is the operating system CSPRNG. A
    // failure must not fall back to timestamps, process IDs or Rust's hash seed.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err("A secure audio scanner pairing code could not be generated.".into());
    }
    let token = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    bytes.fill(0);
    Ok(token)
}

fn serve(
    listener: TcpListener,
    port: u16,
    token: String,
    stopping: Arc<AtomicBool>,
    state: Arc<Mutex<BridgeState>>,
    task: ScanTask,
) {
    let mut job: Option<ActiveJob> = None;
    while !stopping.load(Ordering::Acquire) {
        if job.as_ref().is_some_and(|job| job.thread.is_finished())
            && let Some(finished) = job.take()
        {
            let _ = finished.thread.join();
        }
        match listener.accept() {
            Ok((mut stream, peer)) => {
                if !matches!(peer, SocketAddr::V4(address) if address.ip().is_loopback()) {
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                let reply = match read_request(&mut stream) {
                    Ok(request) => handle_request(request, port, &token, &state, &task, &mut job),
                    Err(RequestError::TooLarge) => {
                        error(413, "Request exceeds its size limit.", false)
                    }
                    Err(RequestError::Timeout) => error(408, "Request timed out.", false),
                    Err(RequestError::Malformed) => error(400, "Malformed request.", false),
                };
                let _ = write_reply(&mut stream, reply);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
    if let Some(job) = job {
        job.cancelled.store(true, Ordering::Release);
        // The scanner has bounded subprocess deadlines and observes this flag;
        // joining prevents child processes outliving disable/app exit.
        let _ = job.thread.join();
    }
}

fn read_request(stream: &mut TcpStream) -> Result<Request, RequestError> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut bytes = Vec::with_capacity(1024);
    let header_end;
    loop {
        if Instant::now() >= deadline {
            return Err(RequestError::Timeout);
        }
        if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            header_end = index + 4;
            break;
        }
        if bytes.len() >= MAX_HEADER_BYTES {
            return Err(RequestError::TooLarge);
        }
        let mut byte = [0_u8];
        match stream.read(&mut byte) {
            Ok(1) => bytes.push(byte[0]),
            Ok(_) => return Err(RequestError::Malformed),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => return Err(RequestError::Malformed),
        }
    }
    let (mut request, content_length) = parse_head(&bytes[..header_end])?;
    let mut body = vec![0_u8; content_length];
    let mut received = 0;
    while received < content_length {
        if Instant::now() >= deadline {
            return Err(RequestError::Timeout);
        }
        match stream.read(&mut body[received..]) {
            Ok(0) => return Err(RequestError::Malformed),
            Ok(count) => received += count,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => return Err(RequestError::Malformed),
        }
    }
    request.body = body;
    Ok(request)
}

fn parse_head(bytes: &[u8]) -> Result<(Request, usize), RequestError> {
    if bytes.len() > MAX_HEADER_BYTES {
        return Err(RequestError::TooLarge);
    }
    if !bytes.is_ascii() || !bytes.ends_with(b"\r\n\r\n") {
        return Err(RequestError::Malformed);
    }
    let head = std::str::from_utf8(bytes).map_err(|_| RequestError::Malformed)?;
    let mut lines = head[..head.len() - 4].split("\r\n");
    let mut first = lines.next().ok_or(RequestError::Malformed)?.split(' ');
    let method = first.next().ok_or(RequestError::Malformed)?;
    let path = first.next().ok_or(RequestError::Malformed)?;
    if first.next() != Some("HTTP/1.1")
        || first.next().is_some()
        || !matches!(method, "GET" | "POST")
        || !path.starts_with('/')
        || path.bytes().any(|byte| byte <= 32 || byte >= 127)
    {
        return Err(RequestError::Malformed);
    }
    let mut headers = Vec::new();
    let mut names = HashSet::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(RequestError::Malformed)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || value.bytes().any(|byte| byte < 32 || byte == 127)
        {
            return Err(RequestError::Malformed);
        }
        let name = name.to_ascii_lowercase();
        if !names.insert(name.clone()) || matches!(name.as_str(), "transfer-encoding" | "upgrade") {
            return Err(RequestError::Malformed);
        }
        headers.push((name, value.trim_matches(' ').to_string()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map(|(_, value)| value);
    let content_length = match length {
        Some(value) if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
            value.parse::<usize>().map_err(|_| RequestError::TooLarge)?
        }
        Some(_) => return Err(RequestError::Malformed),
        None if method == "POST" => return Err(RequestError::Malformed),
        None => 0,
    };
    if content_length > MAX_BODY_BYTES {
        return Err(RequestError::TooLarge);
    }
    if method == "GET" && content_length != 0 {
        return Err(RequestError::Malformed);
    }
    Ok((
        Request {
            method: method.into(),
            path: path.into(),
            headers,
            body: Vec::new(),
        },
        content_length,
    ))
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn valid_video_id(video_id: &str) -> bool {
    video_id.len() == 11
        && video_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn error(status: u16, message: &str, origin: bool) -> Reply {
    Reply {
        status,
        body: json!({ "error": message }),
        origin,
    }
}

fn handle_request(
    request: Request,
    port: u16,
    token: &str,
    state: &Arc<Mutex<BridgeState>>,
    task: &ScanTask,
    job: &mut Option<ActiveJob>,
) -> Reply {
    if header(&request, "host") != Some(format!("127.0.0.1:{port}").as_str()) {
        return error(403, "Host is not allowed.", false);
    }
    let origin = match header(&request, "origin") {
        Some(YOUTUBE_ORIGIN) => true,
        Some(_) => return error(403, "Origin is not allowed.", false),
        None => false,
    };
    let supplied =
        header(&request, "authorization").and_then(|value| value.strip_prefix("Bearer "));
    if !supplied.is_some_and(|supplied| constant_time_equal(supplied.as_bytes(), token.as_bytes()))
    {
        return error(401, "Pairing is required.", false);
    }
    if request.method == "POST" && header(&request, "content-type") != Some("application/json") {
        return error(415, "JSON content is required.", origin);
    }
    let Ok(mut data) = state.lock() else {
        return error(503, "Scanner is unavailable.", origin);
    };
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/v1/capabilities") => Reply {
            status: 200,
            origin,
            body: json!({ "schemaVersion": 1, "feature": "full-audio-waveform", "bins": 600,
                "cacheEntries": data.cache.len(), "cacheLimit": MAX_CACHE_ENTRIES,
                "status": data.current.as_ref().map_or("idle", |scan| scan.phase) }),
        },
        ("POST", "/v1/scan") => {
            let Ok(scan): Result<ScanRequest, _> = serde_json::from_slice(&request.body) else {
                return error(400, "A single videoId is required.", origin);
            };
            if !valid_video_id(&scan.video_id) {
                return error(400, "Video ID is invalid.", origin);
            }
            if data
                .cache
                .iter()
                .any(|cached| cached.video_id == scan.video_id)
            {
                return Reply {
                    status: 200,
                    origin,
                    body: json!({ "status": "complete" }),
                };
            }
            if job.is_some() {
                return error(
                    409,
                    "Another audio scan is running. Cancel it or wait.",
                    origin,
                );
            }
            let cancelled = Arc::new(AtomicBool::new(false));
            data.current = Some(ScanStatus {
                video_id: scan.video_id.clone(),
                phase: "scanning",
                error: None,
                cancelled: cancelled.clone(),
            });
            let worker_state = state.clone();
            let worker_cancel = cancelled.clone();
            let worker_task = task.clone();
            let worker_id = scan.video_id;
            let worker = thread::Builder::new()
                .name("audio-scan".into())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        worker_task(&worker_id, worker_cancel.clone())
                    }))
                    .unwrap_or_else(|_| Err("Audio scan failed.".into()));
                    if let Ok(mut data) = worker_state.lock() {
                        if worker_cancel.load(Ordering::Acquire) {
                            if let Some(status) = &mut data.current {
                                status.phase = "cancelled";
                                status.error = None;
                            }
                        } else {
                            match result {
                                Ok(waveform) => {
                                    data.cache.retain(|cached| cached.video_id != worker_id);
                                    data.cache.push_back(waveform);
                                    while data.cache.len() > MAX_CACHE_ENTRIES {
                                        data.cache.pop_front();
                                    }
                                    if let Some(status) = &mut data.current {
                                        status.phase = "complete";
                                    }
                                }
                                Err(error) => {
                                    if let Some(status) = &mut data.current {
                                        status.phase = "failed";
                                        status.error = Some(error);
                                    }
                                }
                            }
                        }
                    }
                });
            match worker {
                Ok(thread) => {
                    *job = Some(ActiveJob { cancelled, thread });
                    Reply {
                        status: 202,
                        origin,
                        body: json!({ "status": "scanning" }),
                    }
                }
                Err(_) => {
                    data.current = None;
                    error(503, "Audio scan could not be started.", origin)
                }
            }
        }
        ("POST", "/v1/cancel") => {
            if request.body != b"{}" {
                return error(400, "An empty JSON object is required.", origin);
            }
            if let Some(status) = &mut data.current
                && matches!(status.phase, "scanning" | "cancelling")
            {
                status.cancelled.store(true, Ordering::Release);
                status.phase = "cancelling";
            }
            Reply {
                status: 200,
                origin,
                body: json!({ "status": "cancelling" }),
            }
        }
        ("GET", path) if path.starts_with("/v1/result/") => {
            let video_id = &path[11..];
            if !valid_video_id(video_id) {
                return error(400, "Video ID is invalid.", origin);
            }
            if let Some(cached) = data.cache.iter().find(|cached| cached.video_id == video_id) {
                return Reply {
                    status: 200,
                    origin,
                    body: json!({ "status": "complete", "waveform": cached }),
                };
            }
            if let Some(status) = data
                .current
                .as_ref()
                .filter(|scan| scan.video_id == video_id)
            {
                return Reply {
                    status: 200,
                    origin,
                    body: json!({ "status": status.phase, "error": status.error }),
                };
            }
            error(404, "No cached waveform exists for this video.", origin)
        }
        _ => error(404, "Unknown scanner route.", origin),
    }
}

fn write_reply(stream: &mut TcpStream, reply: Reply) -> std::io::Result<()> {
    let body = serde_json::to_vec(&reply.body)?;
    let reason = match reply.status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        _ => "Service Unavailable",
    };
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n",
        reply.status,
        reason,
        body.len()
    )?;
    if reply.origin {
        write!(
            stream,
            "Access-Control-Allow-Origin: {YOUTUBE_ORIGIN}\r\nVary: Origin\r\n"
        )?;
    }
    stream.write_all(b"\r\n")?;
    stream.write_all(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn request(method: &str, path: &str, extra: &str, body: &str) -> Request {
        let text = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:47653\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n",
            body.len()
        );
        let (mut request, _) = parse_head(text.as_bytes()).unwrap();
        request.body = body.as_bytes().to_vec();
        request
    }

    fn handle(request: Request) -> Reply {
        let task: ScanTask = Arc::new(|_, _| Err("fixture".into()));
        handle_request(
            request,
            BRIDGE_PORT,
            TOKEN,
            &Arc::new(Mutex::new(BridgeState::default())),
            &task,
            &mut None,
        )
    }

    #[test]
    fn generated_token_has_256_bits_and_is_not_reused() {
        let first = secure_token().unwrap();
        let second = secure_token().unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn every_route_requires_token_and_exact_host() {
        for path in [
            "/v1/capabilities",
            "/v1/result/abcdefghijk",
            "/v1/scan",
            "/v1/cancel",
        ] {
            let method = if path.ends_with("scan") || path.ends_with("cancel") {
                "POST"
            } else {
                "GET"
            };
            let mut value = request(method, path, "", if method == "POST" { "{}" } else { "" });
            value.headers.retain(|(name, _)| name != "authorization");
            assert_eq!(handle(value).status, 401);
            let mut value = request(method, path, "", if method == "POST" { "{}" } else { "" });
            value
                .headers
                .iter_mut()
                .find(|(name, _)| name == "host")
                .unwrap()
                .1 = "localhost:47653".into();
            assert_eq!(handle(value).status, 403);
        }
    }

    #[test]
    fn only_exact_youtube_origin_or_authenticated_no_origin_is_allowed() {
        assert_eq!(
            handle(request("GET", "/v1/capabilities", "", "")).status,
            200
        );
        let allowed = handle(request(
            "GET",
            "/v1/capabilities",
            "Origin: https://www.youtube.com\r\n",
            "",
        ));
        assert_eq!(allowed.status, 200);
        assert!(allowed.origin);
        for origin in [
            "null",
            "https://youtube.com",
            "http://www.youtube.com",
            "https://www.youtube.com.attacker.invalid",
            "https://evil.invalid",
        ] {
            let rejected = handle(request(
                "GET",
                "/v1/capabilities",
                &format!("Origin: {origin}\r\n"),
                "",
            ));
            assert_eq!(rejected.status, 403);
            assert!(!rejected.origin);
        }
    }

    #[test]
    fn malformed_and_ambiguous_http_is_rejected() {
        for header in [
            "Host: x\r\nHost: y",
            "Content-Length: 0\r\nContent-Length: 0",
            "Content-Length: -1",
            "Content-Length: +1",
            "Transfer-Encoding: chunked",
            "Upgrade: websocket",
            "Host : x",
            "Host:\tx",
            " Folded: yes",
        ] {
            assert!(
                parse_head(format!("GET /v1/capabilities HTTP/1.1\r\n{header}\r\n\r\n").as_bytes())
                    .is_err(),
                "{header}"
            );
        }
        assert!(parse_head(b"POST /v1/scan HTTP/1.1\r\nHost: x\r\n\r\n").is_err());
        assert!(parse_head(b"GET / HTTP/1.1\r\nContent-Length: 1\r\n\r\n").is_err());
        assert!(parse_head(b"GET http://127.0.0.1/ HTTP/1.1\r\n\r\n").is_err());
    }

    #[test]
    fn request_limits_are_checked_before_allocation() {
        assert_eq!(
            parse_head(b"POST /v1/scan HTTP/1.1\r\nContent-Length: 257\r\n\r\n").err(),
            Some(RequestError::TooLarge)
        );
        let huge = format!(
            "GET / HTTP/1.1\r\nLong: {}\r\n\r\n",
            "a".repeat(MAX_HEADER_BYTES)
        );
        assert_eq!(
            parse_head(huge.as_bytes()).err(),
            Some(RequestError::TooLarge)
        );
    }

    #[test]
    fn scan_accepts_only_an_exact_video_id_not_urls_paths_or_extra_fields() {
        for body in [
            r#"{"videoId":"https://youtube.com/watch?v=abcdefghijk"}"#,
            r#"{"videoId":"../abcdefgh"}"#,
            r#"{"videoId":"abcdefghijk","url":"x"}"#,
            r#"{"videoId":"abcdefghijk","videoId":"abcdefghijk"}"#,
        ] {
            assert_eq!(handle(request("POST", "/v1/scan", "", body)).status, 400);
        }
        assert!(valid_video_id("abcDEF12_-3"));
        assert!(!valid_video_id("abcDEF12_é"));
    }

    #[test]
    fn authentication_compares_every_equal_length_byte() {
        assert!(constant_time_equal(TOKEN.as_bytes(), TOKEN.as_bytes()));
        assert!(!constant_time_equal(b"x", TOKEN.as_bytes()));
        let mut changed = TOKEN.as_bytes().to_vec();
        changed[63] ^= 1;
        assert!(!constant_time_equal(&changed, TOKEN.as_bytes()));
    }

    #[test]
    fn isolated_loopback_lifecycle_cancels_the_only_worker_and_closes_listener() {
        let began = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let began_worker = began.clone();
        let finished_worker = finished.clone();
        let task: ScanTask = Arc::new(move |_, cancelled| {
            began_worker.store(true, Ordering::Release);
            while !cancelled.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
            finished_worker.store(true, Ordering::Release);
            Err("Cancelled".into())
        });
        let mut bridge = AudioBridge::start_on(0, TOKEN.into(), task).unwrap();
        let port = bridge.port;
        let send = |method: &str, path: &str, body: &str| {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(stream, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        };
        assert!(
            send("POST", "/v1/scan", r#"{"videoId":"abcdefghijk"}"#).starts_with("HTTP/1.1 202")
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while !began.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(began.load(Ordering::Acquire));
        assert!(
            send("POST", "/v1/scan", r#"{"videoId":"12345678901"}"#).starts_with("HTTP/1.1 409")
        );
        assert!(send("POST", "/v1/cancel", "{}").starts_with("HTTP/1.1 200"));
        bridge.stop();
        assert!(finished.load(Ordering::Acquire));
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
        assert!(bridge.token.bytes().all(|byte| byte == 0));
    }
}
