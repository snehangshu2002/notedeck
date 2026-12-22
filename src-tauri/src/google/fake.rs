//! A small fake Google for tests: a plain HTTP server on this computer. Later phases add their
//! API routes through `Fake::route`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use super::oauth;

#[derive(Clone)]
pub struct Seen {
    pub method: String,
    pub path: String,
    /// Query of a GET, or the fields of a form body.
    pub fields: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(status: u16, v: serde_json::Value) -> Self {
        Reply { status, headers: vec![("Content-Type", "application/json".into())], body: v.to_string().into_bytes() }
    }

    pub fn error(status: u16, code: &str) -> Self {
        Reply::json(status, serde_json::json!({ "error": code, "error_description": "details that must not be shown" }))
    }
}

type Route = Box<dyn FnMut(&Seen) -> Option<Reply> + Send>;

/// What the fake does at sign-in and after. Change it through `Fake::set`.
pub struct State {
    pub sub: String,
    pub email: String,
    /// The user presses "Cancel" on the consent page.
    pub deny: bool,
    /// Scopes the user unticks.
    pub refused_scope: Option<&'static str>,
    /// `aud` of the ID token; `None`: the client that asked.
    pub aud: Option<String>,
    pub expires_in: u64,
    pub invalid_grant: bool,
    pub revoke_status: u16,
    /// Numbers the tokens handed out.
    pub issued: u32,
    /// (code, challenge, redirect, client, scope) of the open consent.
    pending: Vec<(String, String, String, String, String)>,
    route: Option<Route>,
}

impl Default for State {
    fn default() -> Self {
        State {
            sub: "100".into(),
            email: "ada@example.com".into(),
            deny: false,
            refused_scope: None,
            aud: None,
            expires_in: 3600,
            invalid_grant: false,
            revoke_status: 200,
            issued: 0,
            pending: Vec::new(),
            route: None,
        }
    }
}

#[derive(Clone)]
pub struct Fake {
    pub base: String,
    state: Arc<Mutex<State>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Fake {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fake = Fake {
            base: format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port()),
            state: Arc::default(),
            seen: Arc::default(),
        };
        let server = fake.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                std::thread::spawn(move || server.serve(stream));
            }
        });
        fake
    }

    pub fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
    }

    /// Answers requests first; `None` leaves one to the sign-in routes.
    pub fn route(&self, route: impl FnMut(&Seen) -> Option<Reply> + Send + 'static) {
        lock(&self.state).route = Some(Box::new(route));
    }

    /// The requests to `path` so far.
    pub fn seen(&self, path: &str) -> Vec<Seen> {
        lock(&self.seen).iter().filter(|s| s.path == path).cloned().collect()
    }

    pub fn requests(&self) -> usize {
        lock(&self.seen).len()
    }

    fn serve(&self, mut stream: TcpStream) {
        let Some(seen) = read(&mut stream) else { return };
        lock(&self.seen).push(seen.clone());
        let reply = {
            let mut state = lock(&self.state);
            state.route.as_mut().and_then(|r| r(&seen)).unwrap_or_else(|| answer(&mut state, &seen))
        };
        let mut head = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n", reply.status, reply.body.len());
        for (k, v) in &reply.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(b"\r\n");
        let _ = stream.write_all(&reply.body);
    }
}

fn pairs(query: &str) -> Vec<(String, String)> {
    let url = reqwest::Url::parse(&format!("http://x/?{query}")).unwrap();
    url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn read(stream: &mut TcpStream) -> Option<Seen> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        let n = stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        data.extend_from_slice(&chunk[..n]);
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
    };
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let length: usize = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = data[end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        body.extend_from_slice(&chunk[..n]);
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let form = headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.starts_with("application/x-www-form-urlencoded"));
    let fields = if form { pairs(&String::from_utf8_lossy(&body)) } else { pairs(query) };
    Some(Seen { method, path: path.to_string(), fields, headers, body })
}

fn id_token(claims: serde_json::Value) -> String {
    format!("e30.{}.c2ln", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn answer(state: &mut State, seen: &Seen) -> Reply {
    let field = |name: &str| seen.field(name).unwrap_or_default().to_string();
    match (seen.method.as_str(), seen.path.as_str()) {
        ("GET", "/auth") => {
            let code = format!("code-{}", state.pending.len() + 1);
            let scope: Vec<String> = field("scope").split(' ').filter(|s| Some(*s) != state.refused_scope).map(str::to_string).collect();
            state.pending.push((code.clone(), field("code_challenge"), field("redirect_uri"), field("client_id"), scope.join(" ")));
            let mut back = reqwest::Url::parse(&field("redirect_uri")).unwrap();
            back.query_pairs_mut().append_pair("state", &field("state"));
            if state.deny {
                back.query_pairs_mut().append_pair("error", "access_denied");
            } else {
                back.query_pairs_mut().append_pair("code", &code);
            }
            Reply { status: 302, headers: vec![("Location", back.to_string())], body: Vec::new() }
        }
        ("POST", "/token") if field("grant_type") == "authorization_code" => {
            let Some((_, challenge, redirect, client, scope)) = state.pending.iter().find(|p| p.0 == field("code")).cloned() else {
                return Reply::error(400, "invalid_grant");
            };
            // PKCE: the verifier must match the challenge sent to the consent page.
            if oauth::challenge(&field("code_verifier")) != challenge || field("redirect_uri") != redirect || field("client_id") != client {
                return Reply::error(400, "invalid_grant");
            }
            state.issued += 1;
            let claims = serde_json::json!({
                "iss": "https://accounts.google.com", "aud": state.aud.clone().unwrap_or(client), "exp": 4_000_000_000u64,
                "sub": state.sub, "email": state.email,
            });
            Reply::json(200, serde_json::json!({
                "access_token": format!("access-token-{}", state.issued),
                "refresh_token": format!("refresh-token-{}", state.issued),
                "expires_in": state.expires_in, "scope": scope, "id_token": id_token(claims), "token_type": "Bearer",
            }))
        }
        ("POST", "/token") => {
            if state.invalid_grant {
                return Reply::error(400, "invalid_grant");
            }
            state.issued += 1;
            Reply::json(200, serde_json::json!({ "access_token": format!("access-token-{}", state.issued), "expires_in": 3600 }))
        }
        ("POST", "/revoke") if state.revoke_status == 200 => Reply::json(200, serde_json::json!({})),
        ("POST", "/revoke") if state.revoke_status == 400 => Reply::error(400, "invalid_token"),
        ("POST", "/revoke") => Reply::error(state.revoke_status, "backendError"),
        _ => Reply::error(404, "notFound"),
    }
}
