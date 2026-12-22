//! OAuth 2 for a desktop app: PKCE, a `state` value, and a one-time listener on this computer
//! that the browser is sent back to.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use notedeck_types::google::GoogleParts;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::http::{ApiError, Body, Clock, Http, Method, Request};
use super::secrets::Secret;
use super::Error;

const SCOPE_TASKS: &str = "https://www.googleapis.com/auth/tasks";
const SCOPE_EVENTS: &str = "https://www.googleapis.com/auth/calendar.events";
const SCOPE_CALENDARS: &str = "https://www.googleapis.com/auth/calendar.calendarlist.readonly";

/// How long the user has to finish in the browser.
pub const SIGN_IN_LIMIT: Duration = Duration::from_secs(5 * 60);
/// Browsers send every cookie they hold for 127.0.0.1, whatever the port, and local
/// development servers can leave large ones.
const MAX_REQUEST: usize = 64 * 1024;
const CONNECTION_LIMIT: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 16;
/// The request line is to arrive within this: a browser sends it at once.
const LINE_LIMIT: Duration = Duration::from_secs(2);

/// An OAuth client. A desktop client's secret is not truly secret, but it is treated as one.
#[derive(Clone, Debug)]
pub struct ClientCreds {
    pub id: String,
    pub secret: Option<Secret>,
}

pub fn scopes(parts: GoogleParts) -> String {
    let mut scopes = vec!["openid", "email"];
    if parts.tasks {
        scopes.push(SCOPE_TASKS);
    }
    if parts.calendar {
        scopes.extend([SCOPE_EVENTS, SCOPE_CALENDARS]);
    }
    scopes.join(" ")
}

/// What a `scope` value from Google allows.
pub fn granted(scope: &str) -> GoogleParts {
    let has = |s: &str| scope.split_whitespace().any(|g| g == s);
    GoogleParts { tasks: has(SCOPE_TASKS), calendar: has(SCOPE_EVENTS) && has(SCOPE_CALENDARS) }
}

fn random() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    super::http::provider()
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| Error::Other("No random numbers are available".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// What a finished sign-in gives. No `Debug`.
pub struct SignedIn {
    pub sub: String,
    pub email: String,
    pub scope: String,
    pub refresh: Secret,
    pub access: Secret,
    pub expires: u64,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: Secret,
    #[serde(default)]
    expires_in: u64,
    refresh_token: Option<Secret>,
    scope: Option<String>,
    id_token: Option<Secret>,
}

/// `repeatable`: whether it may be sent again after Google failed. A code works only once; a
/// refresh token can be used again.
fn token_request(http: &Http, client: &ClientCreds, mut fields: Vec<(&'static str, Secret)>, repeatable: bool) -> Request {
    fields.push(("client_id", Secret::new(client.id.clone())));
    if let Some(secret) = &client.secret {
        fields.push(("client_secret", secret.clone()));
    }
    let mut request = Request::new(Method::POST, &http.endpoints.token);
    request.body = Body::Form(fields);
    request.idempotent = repeatable;
    // Someone is waiting: don't back off for minutes.
    request.retries = 2;
    request
}

/// The whole sign-in: listen, open the browser, wait for it to come back, fetch the tokens.
pub fn sign_in(
    http: &Http,
    clock: &dyn Clock,
    client: &ClientCreds,
    parts: GoogleParts,
    cancel: &AtomicBool,
    limit: Duration,
    open_browser: &dyn Fn(&str) -> Result<(), String>,
    // Takes a token that was issued but can't be used because its account is unknown.
    unusable: &dyn Fn(Secret),
) -> Result<SignedIn, Error> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| Error::Other(format!("Can't listen for the browser: {e}")))?;
    let port = listener.local_addr().map_err(|e| Error::Other(e.to_string()))?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    let (state, verifier) = (random()?, Secret::new(random()?));
    let url = reqwest::Url::parse_with_params(
        &http.endpoints.auth,
        [
            ("client_id", client.id.as_str()),
            ("redirect_uri", &redirect),
            ("response_type", "code"),
            ("scope", &scopes(parts)),
            ("state", &state),
            ("code_challenge", &challenge(verifier.expose())),
            ("code_challenge_method", "S256"),
            ("access_type", "offline"),
            ("prompt", "consent"),
        ],
    )
    .map_err(|_| Error::Other("Bad sign-in address".into()))?;
    open_browser(url.as_str()).map_err(|e| Error::Other(format!("Can't open the browser: {e}")))?;
    let code = wait_for_code(listener, &state, cancel, limit)?;

    let request = token_request(
        http,
        client,
        vec![("grant_type", Secret::new("authorization_code")), ("code", code), ("redirect_uri", Secret::new(redirect)), ("code_verifier", verifier)],
        false,
    );
    let reply: TokenReply = http.send(clock, &request)?.json()?;
    let refresh = reply.refresh_token.filter(|t| !t.is_empty()).ok_or(ApiError::BadReply("no lasting sign-in was given"))?;
    let named = reply.id_token.ok_or(ApiError::BadReply("no account was named")).and_then(|id| account(id.expose(), &client.id, clock.now()));
    let (sub, email) = match named {
        Ok(a) => a,
        Err(e) => {
            unusable(refresh);
            return Err(e.into());
        }
    };
    Ok(SignedIn {
        sub,
        email,
        scope: reply.scope.unwrap_or_default(),
        refresh,
        access: reply.access_token,
        expires: clock.now().saturating_add(reply.expires_in),
    })
}

/// The account in an ID token. Its signature is not checked: it came straight from the token
/// endpoint over TLS (OpenID Connect Core 3.1.3.7).
fn account(id_token: &str, client_id: &str, now: u64) -> Result<(String, String), ApiError> {
    #[derive(Deserialize)]
    struct Claims {
        iss: String,
        aud: String,
        exp: u64,
        sub: String,
        #[serde(default)]
        email: String,
    }
    let bad = ApiError::BadReply("the account could not be read");
    let payload = id_token.split('.').nth(1).ok_or(bad.clone())?;
    let payload = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).map_err(|_| bad.clone())?;
    let claims: Claims = serde_json::from_slice(&payload).map_err(|_| bad.clone())?;
    if claims.aud != client_id {
        return Err(ApiError::BadReply("the sign-in was meant for another app"));
    }
    if !matches!(claims.iss.as_str(), "https://accounts.google.com" | "accounts.google.com") {
        return Err(ApiError::BadReply("the sign-in is not from Google"));
    }
    if claims.exp <= now {
        return Err(ApiError::BadReply("the sign-in has expired; check the computer's clock"));
    }
    if claims.sub.is_empty() {
        return Err(bad);
    }
    Ok((claims.sub, claims.email))
}

pub struct Refreshed {
    pub access: Secret,
    pub expires: u64,
    pub scope: Option<String>,
}

pub fn refresh(http: &Http, clock: &dyn Clock, client: &ClientCreds, token: &Secret) -> Result<Refreshed, ApiError> {
    let request = token_request(http, client, vec![("grant_type", Secret::new("refresh_token")), ("refresh_token", token.clone())], true);
    let reply: TokenReply = http.send(clock, &request)?.json()?;
    Ok(Refreshed { access: reply.access_token, expires: clock.now().saturating_add(reply.expires_in), scope: reply.scope })
}

pub fn revoke(http: &Http, clock: &dyn Clock, token: &Secret) -> Result<(), ApiError> {
    let mut request = Request::new(Method::POST, &http.endpoints.revoke);
    request.body = Body::Form(vec![("token", token.clone())]);
    request.retries = 1;
    match http.send(clock, &request) {
        // Google no longer knows the token: there is nothing left to withdraw.
        Err(ApiError::Rejected { status: 400, reason }) if reason == "invalid_token" => Ok(()),
        other => other.map(|_| ()),
    }
}

enum Answer {
    Code(Secret),
    Denied,
}

/// Serve the loopback address until the browser brings the right `state`. Everything else
/// gets an error page and is otherwise ignored.
fn wait_for_code(listener: TcpListener, state: &str, cancel: &AtomicBool, limit: Duration) -> Result<Secret, Error> {
    let listen_error = |e: std::io::Error| Error::Other(format!("Can't listen for the browser: {e}"));
    listener.set_nonblocking(true).map_err(listen_error)?;
    let (tx, rx) = mpsc::channel();
    // The connections being served, the oldest first.
    let open: Arc<Mutex<VecDeque<(u64, TcpStream)>>> = Arc::default();
    let mut number = 0u64;
    let end = Instant::now() + limit;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        match rx.try_recv() {
            Ok(Answer::Code(code)) => return Ok(code),
            Ok(Answer::Denied) => return Err(Error::Denied),
            Err(_) => {}
        }
        if Instant::now() >= end {
            return Err(Error::TimedOut);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // Each on its own thread, so a connection that says nothing holds nobody up.
                // When there are too many, the oldest goes, never the newest: connections
                // that sit idle can't keep the browser out.
                let Ok(handle) = stream.try_clone() else { continue };
                number += 1;
                {
                    let mut all = open.lock().unwrap_or_else(|e| e.into_inner());
                    all.push_back((number, handle));
                    if all.len() > MAX_CONNECTIONS {
                        if let Some((_, oldest)) = all.pop_front() {
                            let _ = oldest.shutdown(Shutdown::Both);
                        }
                    }
                }
                let (tx, open, state, mine) = (tx.clone(), open.clone(), state.to_string(), number);
                std::thread::spawn(move || {
                    if let Some(answer) = serve(stream, &state) {
                        let _ = tx.send(answer);
                    }
                    open.lock().unwrap_or_else(|e| e.into_inner()).retain(|(n, _)| *n != mine);
                });
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(30)),
            // A connection that was dropped before it was accepted is no reason to give up.
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset | ErrorKind::Interrupted) => {}
            Err(e) => return Err(listen_error(e)),
        }
    }
}

/// The request head, or `None` if it is too long, too slow or cut off.
fn read_head(stream: &mut TcpStream) -> Option<Vec<u8>> {
    stream.set_nonblocking(false).ok()?;
    let began = Instant::now();
    let mut head = Vec::new();
    let mut chunk = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let limit = if head.windows(2).any(|w| w == b"\r\n") { CONNECTION_LIMIT } else { LINE_LIMIT };
        let left = (began + limit).checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => head.extend_from_slice(&chunk[..n]),
        }
        if head.len() > MAX_REQUEST {
            return None;
        }
    }
    Some(head)
}

fn parse(head: &[u8], state: &str) -> Option<Answer> {
    let line = std::str::from_utf8(head).ok()?.lines().next()?;
    let mut words = line.split(' ');
    if words.next()? != "GET" {
        return None;
    }
    let target = words.next()?;
    if !target.starts_with("/?") {
        return None;
    }
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let value = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    if value("state")? != state {
        return None;
    }
    if value("error").is_some() {
        return Some(Answer::Denied);
    }
    value("code").filter(|c| !c.is_empty()).map(|c| Answer::Code(Secret::new(c)))
}

fn serve(mut stream: TcpStream, state: &str) -> Option<Answer> {
    let answer = read_head(&mut stream).and_then(|head| parse(&head, state));
    // Fixed pages: nothing from the request is ever put into them.
    let (status, text) = match &answer {
        Some(Answer::Code(_)) => ("200 OK", "Google's answer reached NoteDeck. You can close this tab and go back to NoteDeck."),
        Some(Answer::Denied) => ("200 OK", "The sign-in was not allowed. You can close this tab and go back to NoteDeck."),
        None => ("400 Bad Request", "This is not the sign-in NoteDeck is waiting for."),
    };
    let page = format!("<!doctype html><meta charset=\"utf-8\"><title>NoteDeck</title><body style=\"font:16px sans-serif;margin:3em\"><p>{text}</p>");
    let _ = stream.set_write_timeout(Some(CONNECTION_LIMIT));
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = stream.shutdown(Shutdown::Write);
    answer
}
