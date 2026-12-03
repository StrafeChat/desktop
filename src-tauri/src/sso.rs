//! Single sign-on's way back into the app (RFC 8252 loopback redirect), the Tauri twin of
//! `electron/src/ssoLoopback.js`.
//!
//! The person signs in at their instance's identity provider in the system browser; the
//! instance's `/auth/sso/callback` page forwards the code and state to
//! `http://127.0.0.1:<port>/sso`, which is this listener. The web client finishes the sign-in
//! with them and the client binding it kept, so the code alone is useless to anyone else.
//!
//! One listener per sign-in, on a port the system picks, bound to 127.0.0.1 only. It takes the
//! first `/sso` request and stops; it gives up after ten minutes or when cancelled.

use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use serde::Serialize;
use tauri::{AppHandle, State};

const TIMEOUT: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_millis(100);

const DONE_PAGE: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Strafe</title>\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<style>body{font-family:system-ui,sans-serif;background:#101216;color:#e6e6e6;display:grid;place-items:center;min-height:100vh;margin:0}\
main{text-align:center;padding:2rem}h1{font-size:1.4rem;margin:0 0 .5rem}p{color:#a0a4ab;margin:0}</style></head>\
<body><main><h1>You're signed in</h1><p>Return to the Strafe app. You can close this tab.</p></main></body></html>";

/// What the browser brought back.
#[derive(Debug, Default, Clone, Serialize, PartialEq)]
pub struct SsoResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

struct Pending {
    rx: Option<mpsc::Receiver<Option<SsoResult>>>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct SsoLoopback(Mutex<HashMap<u16, Pending>>);

/// The code, state and error of a `GET /sso?...` request line; None for anything else.
fn parse_request(head: &str) -> Option<SsoResult> {
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    let url = tauri::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != "/sso" {
        return None;
    }
    let mut out = SsoResult::default();
    for (k, v) in url.query_pairs() {
        if v.is_empty() || v.len() > 4096 {
            continue;
        }
        match k.as_ref() {
            "code" => out.code = Some(v.into_owned()),
            "state" => out.state = Some(v.into_owned()),
            "error" => out.error = Some(v.into_owned()),
            _ => {}
        }
    }
    Some(out)
}

/// Read one request and answer it; Some(result) when it was the `/sso` one.
fn serve(mut stream: TcpStream) -> Option<SsoResult> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = [0u8; 8192];
    let mut len = 0;
    while len < buf.len() {
        match stream.read(&mut buf[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                len += n;
                if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let result = parse_request(&head);
    let response = match result {
        Some(_) => format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n\
             Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nReferrer-Policy: no-referrer\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n{}",
            DONE_PAGE.len(),
            DONE_PAGE
        ),
        None => "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: 9\r\n\r\nNot found".to_string(),
    };
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
    result
}

/// Listen on 127.0.0.1:<any>, answering until the `/sso` request, a cancel or the timeout.
fn start(on_arrive: impl FnOnce() + Send + 'static) -> std::io::Result<(u16, Pending)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if stop.load(Ordering::Relaxed) || Instant::now() > deadline {
                let _ = tx.send(None);
                return;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Some(result) = serve(stream) {
                        let _ = tx.send(Some(result));
                        on_arrive();
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(POLL),
                Err(_) => std::thread::sleep(POLL),
            }
        }
    });
    Ok((port, Pending { rx: Some(rx), cancel }))
}

#[tauri::command]
pub fn sso_listen(app: AppHandle, state: State<'_, SsoLoopback>) -> Result<u16, String> {
    let (port, pending) = start(move || crate::show_main(&app)).map_err(|e| e.to_string())?;
    state.0.lock().unwrap().insert(port, pending);
    Ok(port)
}

#[tauri::command]
pub async fn sso_wait(port: u16, state: State<'_, SsoLoopback>) -> Result<Option<SsoResult>, String> {
    let rx = match state.0.lock().unwrap().get_mut(&port).and_then(|p| p.rx.take()) {
        Some(rx) => rx,
        None => return Ok(None),
    };
    let got = tauri::async_runtime::spawn_blocking(move || rx.recv().ok().flatten())
        .await
        .map_err(|e| e.to_string())?;
    state.0.lock().unwrap().remove(&port);
    Ok(got)
}

#[tauri::command]
pub fn sso_cancel(port: u16, state: State<'_, SsoLoopback>) {
    if let Some(p) = state.0.lock().unwrap().get(&port) {
        p.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_sso_request() {
        let r = parse_request("GET /sso?code=a%2Fb&state=d.l.5000.ff&x=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        assert_eq!(r.code.as_deref(), Some("a/b"));
        assert_eq!(r.state.as_deref(), Some("d.l.5000.ff"));
        assert_eq!(r.error, None);
        assert!(parse_request("GET /favicon.ico HTTP/1.1\r\n\r\n").is_none());
        assert!(parse_request("POST /sso?code=a HTTP/1.1\r\n\r\n").is_none());
        assert!(parse_request("").is_none());
    }

    #[test]
    fn a_real_request_comes_back() {
        let (port, mut pending) = start(|| {}).unwrap();
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"GET /sso?error=access_denied&state=s HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut body = String::new();
        let _ = s.read_to_string(&mut body);
        assert!(body.starts_with("HTTP/1.1 200"));
        let got = pending.rx.take().unwrap().recv().unwrap().unwrap();
        assert_eq!(got.error.as_deref(), Some("access_denied"));
    }

    #[test]
    fn cancel_ends_the_wait() {
        let (_port, mut pending) = start(|| {}).unwrap();
        pending.cancel.store(true, Ordering::Relaxed);
        assert_eq!(pending.rx.take().unwrap().recv().unwrap(), None);
    }
}
