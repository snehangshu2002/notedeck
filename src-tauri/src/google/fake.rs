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
        // Hang up without an answer.
        if reply.status == 0 {
            return;
        }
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

// ------------------------------------------------------------------ the Tasks API

/// What to do with a request instead of the usual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    /// Answer with this status.
    Status(u16),
    /// Answer with this status and error code.
    Reason(u16, &'static str),
    /// Hang up without acting on it.
    HangUp,
    /// Act on it, then hang up: the reply is lost.
    LoseReply,
}

#[derive(Default)]
pub struct Tasks {
    /// (id, title)
    pub lists: Vec<(String, String)>,
    /// id → (list, task)
    pub tasks: std::collections::BTreeMap<String, (String, serde_json::Value)>,
    pub page_size: usize,
    /// (method, part of the path, fault); used once each, in order of matching.
    pub faults: Vec<(&'static str, &'static str, Fault)>,
    /// Left out of lists, but answered when asked for by itself.
    pub unlisted: Vec<String>,
    /// Run once, just before the list of tasks with this ID is answered.
    pub on_list: Option<(String, Box<dyn FnOnce(&mut Tasks) + Send>)>,
    made: u32,
    clock: u32,
}

impl Tasks {
    /// Let time pass, so that older changes fall out of an incremental fetch.
    pub fn advance(&mut self, seconds: u32) {
        self.clock += seconds;
    }

    fn stamp(&mut self) -> String {
        self.clock += 1;
        format!("2026-12-22T{:02}:{:02}:{:02}.000Z", self.clock / 3600 % 24, self.clock / 60 % 60, self.clock % 60)
    }

    /// Change a task as somebody using Google would: `null` removes a field.
    pub fn change(&mut self, id: &str, fields: serde_json::Value) {
        let updated = self.stamp();
        let task = &mut self.tasks.get_mut(id).expect("no such task").1;
        for (k, v) in fields.as_object().unwrap() {
            if v.is_null() {
                task.as_object_mut().unwrap().remove(k);
            } else {
                task[k] = v.clone();
            }
        }
        task["updated"] = updated.into();
    }

    pub fn add(&mut self, list: &str, mut task: serde_json::Value) -> String {
        self.made += 1;
        let id = format!("task-{}", self.made);
        task["id"] = id.clone().into();
        task["updated"] = self.stamp().into();
        task["position"] = format!("{:08}", self.made).into();
        if task.get("status").is_none() {
            task["status"] = "needsAction".into();
        }
        self.tasks.insert(id.clone(), (list.to_string(), task));
        id
    }

    /// The tasks that are not deleted.
    pub fn alive(&self) -> Vec<&serde_json::Value> {
        self.tasks.values().map(|t| &t.1).filter(|t| t["deleted"] != true).collect()
    }

    fn page(&self, items: Vec<serde_json::Value>, seen: &Seen) -> Reply {
        let asked: usize = seen.field("maxResults").and_then(|v| v.parse().ok()).unwrap_or(20);
        let size = if self.page_size > 0 { self.page_size.min(asked) } else { asked };
        let from: usize = seen.field("pageToken").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut body = serde_json::json!({ "items": items.iter().skip(from).take(size).collect::<Vec<_>>() });
        if from + size < items.len() {
            body["nextPageToken"] = (from + size).to_string().into();
        }
        Reply::json(200, body)
    }

    fn answer(&mut self, seen: &Seen) -> Option<Reply> {
        let path = seen.path.strip_prefix("/tasks/v1/")?;
        let fault = self.faults.iter().position(|(m, p, _)| *m == seen.method && seen.path.contains(p)).map(|i| self.faults.remove(i).2);
        match fault {
            Some(Fault::Status(s)) => return Some(Reply::error(s, if s == 403 { "rateLimitExceeded" } else { "backendError" })),
            Some(Fault::Reason(s, reason)) => return Some(Reply::error(s, reason)),
            Some(Fault::HangUp) => return Some(Reply { status: 0, headers: Vec::new(), body: Vec::new() }),
            _ => {}
        }
        let reply = self.act(path, seen);
        if fault == Some(Fault::LoseReply) {
            return Some(Reply { status: 0, headers: Vec::new(), body: Vec::new() });
        }
        Some(reply)
    }

    fn act(&mut self, path: &str, seen: &Seen) -> Reply {
        let body: serde_json::Value = serde_json::from_slice(&seen.body).unwrap_or_default();
        let parts: Vec<&str> = path.split('/').collect();
        match (seen.method.as_str(), parts.as_slice()) {
            ("GET", ["users", "@me", "lists"]) => {
                let items = self.lists.iter().map(|(id, title)| serde_json::json!({ "id": id, "title": title })).collect();
                self.page(items, seen)
            }
            ("GET", ["lists", list, "tasks"]) => {
                if self.on_list.as_ref().is_some_and(|h| h.0 == *list) {
                    let (_, run) = self.on_list.take().expect("just seen");
                    run(self);
                }
                if !self.lists.iter().any(|l| l.0 == *list) {
                    return Reply::error(404, "notFound");
                }
                let yes = |name| seen.field(name) == Some("true");
                let min = seen.field("updatedMin").unwrap_or("").to_string();
                let items = self
                    .tasks
                    .iter()
                    .filter(|(id, (l, t))| {
                        l == list
                            && !self.unlisted.contains(id)
                            && t["updated"].as_str().unwrap_or("") >= min.as_str()
                            && (yes("showDeleted") || t["deleted"] != true)
                            && (yes("showCompleted") && yes("showHidden") || t["status"] != "completed")
                    })
                    .map(|(_, (_, t))| t.clone())
                    .collect();
                self.page(items, seen)
            }
            ("POST", ["lists", list, "tasks"]) => {
                if !self.lists.iter().any(|l| l.0 == *list) {
                    return Reply::error(404, "notFound");
                }
                let id = self.add(list, body);
                Reply::json(200, self.tasks[&id].1.clone())
            }
            (method, ["lists", list, "tasks", id]) => {
                if !self.tasks.get(*id).is_some_and(|t| t.0 == *list) {
                    return Reply::error(404, "notFound");
                }
                match method {
                    "GET" => {}
                    "PATCH" => self.change(id, body),
                    "DELETE" => {
                        self.change(id, serde_json::json!({ "deleted": true }));
                        return Reply { status: 204, headers: Vec::new(), body: Vec::new() };
                    }
                    _ => return Reply::error(404, "notFound"),
                }
                Reply::json(200, self.tasks[*id].1.clone())
            }
            _ => Reply::error(404, "notFound"),
        }
    }
}

impl Fake {
    /// Give the fake a Tasks API with one list, `L1`.
    pub fn tasks(&self) -> Arc<Mutex<Tasks>> {
        let tasks = Arc::new(Mutex::new(Tasks { lists: vec![("L1".into(), "My Tasks".into())], ..Tasks::default() }));
        let shared = tasks.clone();
        self.route(move |seen| lock(&shared).answer(seen));
        tasks
    }

    /// Requests that change something at Google's APIs.
    pub fn writes(&self) -> Vec<(String, String)> {
        lock(&self.seen)
            .iter()
            .filter(|s| s.method != "GET" && s.path.starts_with("/tasks/"))
            .map(|s| (s.method.clone(), s.path.clone()))
            .collect()
    }
}
