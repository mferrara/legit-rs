//! A plain HTTP server on `127.0.0.1` for the URL tests: files, redirects, refusals, oversized and
//! stalled bodies. One request a connection, each on a thread of its own; or, started with
//! [`HttpServer::keep_alive`], many requests a connection on the routes that end their reply, so
//! the tests can count the connections a client opens. It speaks plain `http` only.
//!
//! Routes: `/files/<name>`; `/redirect/<n>/<name>`, `n` relative redirects to the file;
//! `/away/<name>`, to the file on `localhost`; `/elsewhere/<port>/<name>`, to the file on another
//! port; `/with-user/<name>`, to the file with a user and password in the URL;
//! `/redirect-body/<bytes>/<name>`, a redirect whose own body is that long;
//! `/redirect-endless/<name>`, a redirect whose own body never ends; `/expired`, `/missing`,
//! `/broken`; `/status/<code>`, that status with a short body; `/declared-big`; `/endless`; `/stall-headers` and `/stall-body/<name>`;
//! `/slow/<ms>/<name>`, the file after a wait of that many milliseconds;
//! `/gate/<gate>/<name>`, the file once [`HttpServer::open`] has opened that gate;
//! `/cookie/<name>`, the file with a `Set-Cookie`; `/early-redirect/<name>`, a `103 Early Hints`
//! head and then a redirect with no body to the file, in one write, and
//! `/early-redirect-split/<name>`, the same in pieces that split both status lines and the end of
//! the first head.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// What the server holds and has seen.
#[derive(Debug, Default)]
struct State {
    files: HashMap<String, Vec<u8>>,
    /// Every request target received, query included.
    requests: Mutex<Vec<String>>,
    /// The `User-Agent` of every request, or an empty string without one.
    user_agents: Mutex<Vec<String>>,
    /// Bytes of the endless body sent before the client hung up.
    endless_sent: AtomicU64,
    /// Whether the stalled routes may finish.
    released: Mutex<bool>,
    release: Condvar,
    /// The gates opened, for `/gate/<gate>/<name>`.
    gates: Mutex<std::collections::BTreeSet<String>>,
    opened: Condvar,
    /// Keep a connection open after a reply that ends, for the next request.
    keep_alive: bool,
    /// Connections accepted, and connections ended.
    accepted: AtomicU64,
    ended: AtomicU64,
    /// Every request: the connection it came on, numbered from 1 as accepted, and its target, its
    /// `Cookie` and its `Authorization`.
    seen: Mutex<Vec<Seen>>,
}

/// One request, as [`HttpServer::seen`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub connection: u64,
    pub target: String,
    pub cookie: Option<String>,
    pub authorization: Option<String>,
}

/// A running server; it stops with the test process.
#[derive(Debug, Clone)]
pub struct HttpServer {
    pub port: u16,
    state: Arc<State>,
}

impl HttpServer {
    /// Serve `files` under `/files/<name>`, and the other routes below, one request a connection.
    pub fn start(files: Vec<(&str, Vec<u8>)>) -> Self {
        Self::serve(files, false)
    }

    /// The same, keeping a connection open after each reply that ends, as an object store does.
    pub fn keep_alive(files: Vec<(&str, Vec<u8>)>) -> Self {
        Self::serve(files, true)
    }

    fn serve(files: Vec<(&str, Vec<u8>)>, keep_alive: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port is free");
        let port = listener.local_addr().expect("an address").port();
        let state = Arc::new(State {
            files: files
                .into_iter()
                .map(|(name, bytes)| (name.to_owned(), bytes))
                .collect(),
            keep_alive,
            ..State::default()
        });
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = Arc::clone(&shared);
                let connection = state.accepted.fetch_add(1, Ordering::SeqCst) + 1;
                std::thread::spawn(move || {
                    connect(stream, &state, port, connection);
                    state.ended.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        Self { port, state }
    }

    /// The URL of `target` on this server, by its address.
    pub fn url(&self, target: &str) -> String {
        format!("http://127.0.0.1:{}{target}", self.port)
    }

    /// Every request target received so far.
    pub fn requests(&self) -> Vec<String> {
        self.state
            .requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The `User-Agent` of every request so far.
    pub fn user_agents(&self) -> Vec<String> {
        self.state
            .user_agents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Connections accepted so far.
    pub fn connections(&self) -> u64 {
        self.state.accepted.load(Ordering::SeqCst)
    }

    /// Connections the client or the server has closed so far.
    pub fn closed(&self) -> u64 {
        self.state.ended.load(Ordering::SeqCst)
    }

    /// Every request so far, with the connection it came on.
    pub fn seen(&self) -> Vec<Seen> {
        self.state.seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The bytes `/endless` and `/redirect-endless` sent before their client stopped reading.
    pub fn endless_sent(&self) -> u64 {
        self.state.endless_sent.load(Ordering::SeqCst)
    }

    /// Let the requests waiting at `/gate/<gate>/...` have their file.
    pub fn open(&self, gate: &str) {
        self.state
            .gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(gate.to_owned());
        self.state.opened.notify_all();
    }

    /// Let the stalled routes finish.
    pub fn release(&self) {
        *self.state.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.state.release.notify_all();
    }
}

/// Wait until `gate` is opened, or 30 s.
fn wait_for_gate(state: &State, gate: &str) {
    let gates = state.gates.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = state
        .opened
        .wait_timeout_while(gates, Duration::from_secs(30), |gates| !gates.contains(gate));
}

/// Wait until the stalled routes are released, or 30 s.
fn stall(state: &State) {
    let released = state.released.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = state
        .release
        .wait_timeout_while(released, Duration::from_secs(30), |released| !*released);
}

/// A chunked body with no end, sent until the client stops reading, or 1 GiB.
fn endless(stream: &mut TcpStream, state: &State) {
    let chunk = [7u8; 16 * 1024];
    loop {
        let written = write!(stream, "{:x}\r\n", chunk.len())
            .and_then(|()| stream.write_all(&chunk))
            .and_then(|()| stream.write_all(b"\r\n"));
        if written.is_err() {
            break;
        }
        state.endless_sent.fetch_add(chunk.len() as u64, Ordering::SeqCst);
        if state.endless_sent.load(Ordering::SeqCst) > 1 << 30 {
            break;
        }
    }
}

/// Answer the requests of one connection: one, or with keep-alive as many as come, until a reply
/// that doesn't end or the client closes.
fn connect(mut stream: TcpStream, state: &State, port: u16, connection: u64) {
    loop {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
            match stream.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        if !answer(&mut stream, state, port, connection, &head) || !state.keep_alive {
            return;
        }
    }
}

/// A header's value in a request head, without case in its name.
fn header(head: &str, wanted: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case(wanted)
            .then(|| value.trim().to_owned())
    })
}

/// Answer one request, and say whether its reply ended so the connection may carry another.
fn answer(stream: &mut TcpStream, state: &State, port: u16, connection: u64, head: &str) -> bool {
    let target = head.split(' ').nth(1).unwrap_or("/").to_owned();
    let user_agent = header(head, "user-agent").unwrap_or_default();
    state.seen.lock().unwrap_or_else(PoisonError::into_inner).push(Seen {
        connection,
        target: target.clone(),
        cookie: header(head, "cookie"),
        authorization: header(head, "authorization"),
    });
    state
        .user_agents
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(user_agent);
    state
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(target.clone());
    let path = target.split('?').next().unwrap_or("/");
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let close = if state.keep_alive { "" } else { "Connection: close\r\n" };
    let reply = |stream: &mut TcpStream, status: &str, headers: &str, body: &[u8]| {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{close}{headers}\r\n",
            body.len()
        );
        let _ = stream.write_all(body);
        true
    };
    match parts.as_slice() {
        ["files", name] => match state.files.get(*name) {
            Some(bytes) => reply(stream, "200 OK", "Content-Type: image/png\r\n", bytes),
            None => reply(stream, "404 Not Found", "", b"not found"),
        },
        ["early-redirect" | "early-redirect-split", name] => {
            let reply = format!(
                "HTTP/1.1 103 Early Hints\r\nLink: </files/{name}>; rel=preload\r\n\r\nHTTP/1.1 302 Found\r\nLocation: /files/{name}\r\nContent-Length: 0\r\n{close}\r\n"
            );
            if parts[0] == "early-redirect" {
                return stream.write_all(reply.as_bytes()).is_ok();
            }
            let _ = stream.set_nodelay(true);
            let second = reply.find("\r\n\r\n").unwrap_or(0) + 3;
            let mut rest = reply.as_bytes();
            for cut in [6, 4, second - 10, 3, 6] {
                let (piece, after) = rest.split_at(cut.min(rest.len()));
                if stream.write_all(piece).and_then(|()| stream.flush()).is_err() {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
                rest = after;
            }
            stream.write_all(rest).is_ok()
        }
        ["redirect", count, name] => {
            let count: u32 = count.parse().unwrap_or(0);
            let next = if count <= 1 {
                format!("/files/{name}")
            } else {
                format!("/redirect/{}/{name}", count - 1)
            };
            reply(stream, "302 Found", &format!("Location: {next}\r\n"), b"")
        }
        ["elsewhere", other, name] => {
            let location = format!("Location: http://127.0.0.1:{other}/files/{name}\r\n");
            reply(stream, "302 Found", &location, b"")
        }
        ["with-user", name] => {
            let location = format!("Location: http://user:PASSWORD-SECRET@127.0.0.1:{port}/files/{name}\r\n");
            reply(stream, "302 Found", &location, b"")
        }
        ["redirect-body", bytes, name] => {
            let body = vec![b'r'; bytes.parse().unwrap_or(0)];
            reply(stream, "302 Found", &format!("Location: /files/{name}\r\n"), &body)
        }
        ["redirect-endless", name] => {
            let _ = write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: /files/{name}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            );
            endless(stream, state);
            false
        }
        ["slow", ms, name] => {
            std::thread::sleep(Duration::from_millis(ms.parse().unwrap_or(0)));
            match state.files.get(*name) {
                Some(bytes) => reply(stream, "200 OK", "Content-Type: image/png\r\n", bytes),
                None => reply(stream, "404 Not Found", "", b"not found"),
            }
        }
        ["gate", gate, name] => {
            wait_for_gate(state, gate);
            match state.files.get(*name) {
                Some(bytes) => reply(stream, "200 OK", "Content-Type: image/png\r\n", bytes),
                None => reply(stream, "404 Not Found", "", b"not found"),
            }
        }
        ["cookie", name] => match state.files.get(*name) {
            Some(bytes) => reply(stream, "200 OK", "Set-Cookie: session=COOKIE-SECRET; Path=/\r\n", bytes),
            None => reply(stream, "404 Not Found", "", b"not found"),
        },
        ["away", name] => {
            let location = format!("Location: http://localhost:{port}/files/{name}\r\n");
            reply(stream, "302 Found", &location, b"")
        }
        ["expired"] => reply(stream, "403 Forbidden", "", b"<Error>Request has expired</Error>"),
        ["missing"] => reply(stream, "404 Not Found", "", b"not found"),
        ["broken"] => reply(stream, "500 Internal Server Error", "", b"oops"),
        ["status", code] => reply(stream, &format!("{code} Status"), "", b"refused"),
        ["declared-big"] => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000000\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(&[0u8; 1024]);
            false
        }
        ["endless"] => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
            endless(stream, state);
            false
        }
        ["stall-headers"] => {
            stall(state);
            false
        }
        ["stall-body", name] => {
            let bytes = state.files.get(*name).cloned().unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(&bytes[..bytes.len() / 2]);
            let _ = stream.flush();
            stall(state);
            let _ = stream.write_all(&bytes[bytes.len() / 2..]);
            false
        }
        _ => reply(stream, "404 Not Found", "", b"not found"),
    }
}
