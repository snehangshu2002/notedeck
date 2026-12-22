//! The one HTTP client for Google: timeouts, no redirects, a size cap, typed errors and
//! backoff. Error values never carry a URL, a response body or a token.

use std::fmt;
use std::io::Read;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::blocking::Client;
pub use reqwest::Method;

use super::secrets::Secret;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For each request as a whole (the blocking client has no separate read timeout).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_RESPONSE: u64 = 8 * 1024 * 1024;
/// How much of a list, over all its pages, is taken. A longer one is an error, so that what
/// was not read is never taken for deleted.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub items: usize,
    pub bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { items: 20_000, bytes: 64 * 1024 * 1024 }
    }
}

pub const MAX_BACKOFF: Duration = Duration::from_secs(64);

/// The TLS and random-number provider. rustls marks ring as deprecated for lacking
/// post-quantum key exchange; its other provider (aws-lc-rs) would add a large C library.
#[allow(deprecated)]
pub fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// A plain client for playing the browser against a fake server (tests and debug builds).
#[cfg(any(test, debug_assertions))]
pub fn fake_browser() -> Client {
    let _ = provider().install_default();
    Client::builder().no_proxy().build().expect("a client without settings can be built")
}

/// Time and chance, so tests need neither wait nor guess.
pub trait Clock {
    /// Seconds since 1970.
    fn now(&self) -> u64;
    fn sleep(&self, time: Duration);
    /// `sleep` that may end early once `go` says no.
    fn pause(&self, time: Duration, _go: &dyn Fn() -> bool) {
        self.sleep(time);
    }
    /// What the request was for is over: don't send it again.
    fn cancelled(&self) -> bool {
        false
    }
    /// Up to a second added to a backoff pause.
    fn jitter(&self) -> Duration;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn pause(&self, time: Duration, go: &dyn Fn() -> bool) {
        let end = std::time::Instant::now() + time;
        while go() {
            let Some(left) = end.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) else { break };
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    fn jitter(&self) -> Duration {
        Duration::from_millis(u64::from(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos())) % 1000)
    }
}

/// Where Google is.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub auth: String,
    pub token: String,
    pub revoke: String,
    /// Base of the Tasks API (used from phase 2).
    #[allow(dead_code)]
    pub tasks: String,
    /// Base of the Calendar API (used from phase 3).
    #[allow(dead_code)]
    pub calendar: String,
    /// A test server on this computer: plain HTTP, no proxy.
    local: bool,
}

impl Endpoints {
    pub fn google() -> Self {
        Endpoints {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: "https://oauth2.googleapis.com/token".into(),
            revoke: "https://oauth2.googleapis.com/revoke".into(),
            tasks: "https://tasks.googleapis.com/tasks/v1".into(),
            calendar: "https://www.googleapis.com/calendar/v3".into(),
            local: false,
        }
    }

    /// Every address on a fake server, which must be `http://127.0.0.1:<port>` (or `[::1]`).
    #[cfg(any(test, debug_assertions))]
    pub fn fake(base: &str) -> Result<Self, String> {
        let refused = || "NOTEDECK_GOOGLE_FAKE must be http://127.0.0.1:<port>".to_string();
        let url = reqwest::Url::parse(base).map_err(|_| refused())?;
        let loopback = url.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()).is_some_and(|ip| ip.is_loopback());
        let bare = url.username().is_empty() && url.password().is_none() && url.path() == "/" && url.query().is_none() && url.fragment().is_none();
        let Some(port) = url.port() else { return Err(refused()) };
        if url.scheme() != "http" || !loopback || !bare {
            return Err(refused());
        }
        let base = format!("http://{}:{port}", url.host_str().unwrap_or_default());
        Ok(Endpoints {
            auth: format!("{base}/auth"),
            token: format!("{base}/token"),
            revoke: format!("{base}/revoke"),
            tasks: format!("{base}/tasks/v1"),
            calendar: format!("{base}/calendar/v3"),
            local: true,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// Google could not be reached.
    Offline,
    Unauthorized,
    /// The client ID or its secret is wrong. Says nothing about the sign-in itself.
    InvalidClient,
    /// The refresh token or code is no longer accepted.
    InvalidGrant,
    RateLimited { retry_after: Option<Duration> },
    NotFound,
    /// 409
    Conflict,
    /// 410
    Gone,
    /// 412
    PreconditionFailed,
    /// Any other refusal that repeating would not change. `reason` is Google's short error code.
    Rejected { status: u16, reason: String },
    Server { status: u16 },
    BadReply(&'static str),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ApiError::Offline => f.write_str("Google can't be reached. Check the internet connection"),
            ApiError::Unauthorized => f.write_str("Google did not accept the sign-in"),
            ApiError::InvalidClient => f.write_str("Google refused the client ID or secret. Check the client ID and secret (under Advanced)"),
            ApiError::InvalidGrant => f.write_str("The Google sign-in is no longer valid"),
            ApiError::RateLimited { .. } => f.write_str("Google asks to slow down. Try again later"),
            ApiError::NotFound => f.write_str("Not found at Google"),
            ApiError::Conflict => f.write_str("Google already has this"),
            ApiError::Gone => f.write_str("Google no longer has this"),
            ApiError::PreconditionFailed => f.write_str("It was changed at Google in the meantime"),
            ApiError::Rejected { status, reason } if reason.is_empty() => write!(f, "Google refused the request ({status})"),
            ApiError::Rejected { status, reason } => write!(f, "Google refused the request ({status}, {reason})"),
            ApiError::Server { status } => write!(f, "Google had a problem ({status}). Try again later"),
            ApiError::BadReply(what) => write!(f, "Unexpected reply from Google: {what}"),
        }
    }
}

pub enum Body {
    Empty,
    Json(serde_json::Value),
    Form(Vec<(&'static str, Secret)>),
}

/// One call. No `Debug`: it can carry tokens.
pub struct Request {
    pub method: Method,
    pub url: String,
    pub query: Vec<(&'static str, String)>,
    /// Such as `If-Match`.
    pub headers: Vec<(&'static str, String)>,
    pub body: Body,
    pub bearer: Option<Secret>,
    /// Whether sending it twice is harmless, so that a server error may be retried. A rate
    /// limit is always retried: Google did not act on the request.
    pub idempotent: bool,
    pub retries: u32,
}

impl Request {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        let idempotent = method == Method::GET;
        Request { method, url: url.into(), query: Vec::new(), headers: Vec::new(), body: Body::Empty, bearer: None, idempotent, retries: 5 }
    }
}

pub struct Response {
    pub body: Vec<u8>,
    /// The `ETag` header, for `If-Match` (Calendar events also carry it in their JSON).
    #[allow(dead_code)] // used from phase 2
    pub etag: Option<String>,
}

impl Response {
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, ApiError> {
        // serde's message can quote the body, so it is not passed on.
        serde_json::from_slice(&self.body).map_err(|_| ApiError::BadReply("not the expected data"))
    }
}

pub struct Http {
    pub endpoints: Endpoints,
    client: OnceLock<Client>,
}

impl Http {
    pub fn new(endpoints: Endpoints) -> Self {
        Http { endpoints, client: OnceLock::new() }
    }

    /// Built on first use, on the calling thread: never from async code.
    pub(super) fn client(&self) -> Result<&Client, ApiError> {
        if let Some(c) = self.client.get() {
            return Ok(c);
        }
        // An error means a provider is already installed, which is as good.
        let _ = provider().install_default();
        let mut builder = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("NoteDeck/", env!("CARGO_PKG_VERSION")));
        builder = if self.endpoints.local { builder.no_proxy() } else { builder.https_only(true) };
        let client = builder.build().map_err(|_| ApiError::BadReply("the secure connection could not be set up"))?;
        Ok(self.client.get_or_init(|| client))
    }

    /// Send, repeating with growing pauses when Google asks to slow down (or, for a request
    /// that may be repeated, fails itself).
    pub fn send(&self, clock: &dyn Clock, request: &Request) -> Result<Response, ApiError> {
        let mut attempt = 0;
        loop {
            let error = match self.once(request) {
                Ok(r) => return Ok(r),
                Err(e) => e,
            };
            let asked = match &error {
                ApiError::RateLimited { retry_after } => *retry_after,
                ApiError::Server { .. } if request.idempotent => None,
                _ => return Err(error),
            };
            // A longer wait than our longest is left to the caller's next round.
            if attempt >= request.retries || asked.is_some_and(|d| d > MAX_BACKOFF) {
                return Err(error);
            }
            let pause = asked.unwrap_or_else(|| (Duration::from_secs(1 << attempt.min(6)) + clock.jitter()).min(MAX_BACKOFF));
            clock.sleep(pause);
            if clock.cancelled() {
                return Err(error);
            }
            attempt += 1;
        }
    }

    fn once(&self, request: &Request) -> Result<Response, ApiError> {
        let mut builder = self.client()?.request(request.method.clone(), &request.url);
        if !request.query.is_empty() {
            builder = builder.query(&request.query);
        }
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        if let Some(token) = &request.bearer {
            builder = builder.bearer_auth(token.expose());
        }
        builder = match &request.body {
            Body::Empty if request.method == Method::POST => builder.header("content-length", "0"),
            Body::Empty => builder,
            Body::Json(v) => builder.json(v),
            Body::Form(fields) => builder.form(&fields.iter().map(|(k, v)| (*k, v.expose())).collect::<Vec<_>>()),
        };
        let reply = builder.send().map_err(|e| if e.is_builder() { ApiError::BadReply("the request could not be made") } else { ApiError::Offline })?;
        let status = reply.status().as_u16();
        let retry_after = reply
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok())
            .map(Duration::from_secs);
        let etag = reply.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_string);
        let mut body = Vec::new();
        reply.take(MAX_RESPONSE + 1).read_to_end(&mut body).map_err(|_| ApiError::Offline)?;
        if body.len() as u64 > MAX_RESPONSE {
            return Err(ApiError::BadReply("too large"));
        }
        match status {
            200..=299 => Ok(Response { body, etag }),
            _ => Err(classify(status, &body, retry_after)),
        }
    }
}

/// Google's short error code, from either of its two error shapes. Anything that doesn't look
/// like a code is dropped, so a message can't smuggle a value into an error text.
fn reason(body: &[u8]) -> String {
    let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let code = v["error"].as_str().or_else(|| v["error"]["errors"][0]["reason"].as_str()).unwrap_or("");
    let plain = code.len() <= 40 && code.chars().all(|c| c.is_ascii_alphabetic() || c == '_');
    if plain { code.to_string() } else { String::new() }
}

fn classify(status: u16, body: &[u8], retry_after: Option<Duration>) -> ApiError {
    let reason = reason(body);
    // Google words a missing secret as a bad request. The description is looked at, never shown.
    let no_secret = || {
        let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        v["error_description"].as_str().is_some_and(|d| d.contains("client_secret"))
    };
    match status {
        400 | 401 if reason == "invalid_client" => ApiError::InvalidClient,
        400 if reason == "invalid_request" && no_secret() => ApiError::InvalidClient,
        400 if reason == "invalid_grant" => ApiError::InvalidGrant,
        401 => ApiError::Unauthorized,
        403 if matches!(reason.as_str(), "rateLimitExceeded" | "userRateLimitExceeded") => ApiError::RateLimited { retry_after },
        404 => ApiError::NotFound,
        409 => ApiError::Conflict,
        410 => ApiError::Gone,
        412 => ApiError::PreconditionFailed,
        429 => ApiError::RateLimited { retry_after },
        500..=599 => ApiError::Server { status },
        _ => ApiError::Rejected { status, reason },
    }
}
