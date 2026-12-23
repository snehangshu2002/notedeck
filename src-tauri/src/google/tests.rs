//! The sign-in against the fake server, with the memory store: no real keyring, no Google.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::mpsc;

use super::fake::{Fake, Reply};
use super::http::{fake_browser, Http, Method, MAX_BACKOFF};
use super::secrets::{MemoryStore, TokenStore, Unavailable};
use super::*;

const BOTH: GoogleParts = GoogleParts { tasks: true, calendar: true };

#[derive(Clone, Default)]
pub(super) struct TestClock {
    pub(super) ahead: Arc<AtomicU64>,
    pub(super) slept: Arc<Mutex<Vec<Duration>>>,
    /// Run once, during the next pause.
    pub(super) on_sleep: Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>,
}

impl Clock for TestClock {
    fn now(&self) -> u64 {
        SystemClock.now() + self.ahead.load(Ordering::SeqCst)
    }

    fn sleep(&self, time: Duration) {
        lock(&self.slept).push(time);
        let run = lock(&self.on_sleep).take();
        if let Some(run) = run {
            run();
        }
    }

    fn jitter(&self) -> Duration {
        Duration::from_millis(250)
    }
}

#[derive(Clone, Default)]
pub(super) struct TestSettings(Arc<Mutex<(String, bool)>>);

impl ClientSettings for TestSettings {
    fn own_client(&self) -> (String, bool) {
        lock(&self.0).clone()
    }

    fn set_own_client(&self, id: &str, secret_saved: bool) -> Result<(), String> {
        *lock(&self.0) = (id.into(), secret_saved);
        Ok(())
    }
}

/// A memory store that outlives the `Google` using it, like a keyring over a restart.
#[derive(Clone, Default)]
pub(super) struct Shared(Arc<MemoryStore>);

impl TokenStore for Shared {
    fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
        self.0.get(key)
    }
    fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable> {
        self.0.set(key, value)
    }
    fn delete(&self, key: &str) -> Result<(), Unavailable> {
        self.0.delete(key)
    }
}

struct Missing;

impl TokenStore for Missing {
    fn get(&self, _: &str) -> Result<Option<Secret>, Unavailable> {
        Err(Unavailable)
    }
    fn set(&self, _: &str, _: &Secret) -> Result<(), Unavailable> {
        Err(Unavailable)
    }
    fn delete(&self, _: &str) -> Result<(), Unavailable> {
        Err(Unavailable)
    }
}

struct Rig {
    fake: Fake,
    clock: TestClock,
    keyring: Shared,
    settings: TestSettings,
    dir: PathBuf,
    changes: Arc<AtomicUsize>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(super) fn builtin() -> ClientCreds {
    ClientCreds { id: "builtin-id".into(), secret: Some(Secret::new("builtin-secret")) }
}

impl Rig {
    fn new() -> Self {
        Rig {
            fake: Fake::start(),
            clock: TestClock::default(),
            keyring: Shared::default(),
            settings: TestSettings::default(),
            dir: std::env::temp_dir().join(format!("notedeck-google-{}", uuid::Uuid::new_v4())),
            changes: Arc::default(),
        }
    }

    fn build(&self, keeper: Box<dyn TokenStore>, builtin: Option<ClientCreds>) -> Google {
        let changes = self.changes.clone();
        Google::new(
            self.dir.join("google"),
            Endpoints::fake(&self.fake.base).unwrap(),
            Box::new(self.clock.clone()),
            Secrets::new(keeper),
            Box::new(self.settings.clone()),
            builtin,
            Box::new(move || {
                changes.fetch_add(1, Ordering::SeqCst);
            }),
        )
    }

    fn google(&self) -> Google {
        self.build(Box::new(self.keyring.clone()), Some(builtin()))
    }
}

/// Plays the browser: the fake consent page redirects to NoteDeck's loopback address.
pub(super) fn browser(url: &str) -> Result<(), String> {
    let url = url.to_string();
    std::thread::spawn(move || {
        let _ = fake_browser().get(url).send();
    });
    Ok(())
}

fn get(url: &str) -> u16 {
    fake_browser().get(url).send().unwrap().status().as_u16()
}

#[test]
fn signs_in_with_pkce_and_keeps_no_token_on_disk() {
    let rig = Rig::new();
    let google = rig.google();
    assert_eq!(google.status(), GoogleStatus { builtin_client: true, ..Default::default() });
    assert_eq!(google.access_token("100"), Err(Error::NotConnected));
    // Nothing is created or sent until someone signs in.
    assert!(!rig.dir.exists() && rig.fake.requests() == 0);

    google.connect(BOTH, &browser).unwrap();
    let account = google.status().account.unwrap();
    assert_eq!(account, GoogleAccount { email: "ada@example.com".into(), wanted: BOTH, granted: BOTH, client_id: "builtin-id".into(), uses_builtin: true, ..Default::default() });
    assert!(rig.changes.load(Ordering::SeqCst) >= 2);

    let asked = &rig.fake.seen("/auth")[0];
    assert_eq!(asked.field("code_challenge_method"), Some("S256"));
    assert_eq!(asked.field("access_type"), Some("offline"));
    assert_eq!(asked.field("prompt"), Some("consent"));
    assert_eq!(asked.field("scope").unwrap(), oauth::scopes(BOTH));
    assert!(asked.field("redirect_uri").unwrap().starts_with("http://127.0.0.1:"));
    let exchanged = &rig.fake.seen("/token")[0];
    assert_eq!(exchanged.field("client_secret"), Some("builtin-secret"));
    assert!(exchanged.field("code_verifier").unwrap().len() >= 43);

    // Still signed in after a restart, with one refresh.
    let later = rig.google();
    assert!(!later.status().account.unwrap().needs_reconnect);
    assert_eq!(later.access_token("100").unwrap().expose(), "access-token-2");
    for file in std::fs::read_dir(rig.dir.join("google")).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for secret in ["access-token", "refresh-token-", "builtin-secret", "code-1"] {
            assert!(!text.contains(secret), "{secret} is on disk");
        }
    }
}

#[test]
fn only_the_ticked_parts_are_asked_for_and_a_refused_one_is_shown() {
    let rig = Rig::new();
    let google = rig.google();
    let tasks = GoogleParts { tasks: true, calendar: false };
    google.connect(tasks, &browser).unwrap();
    assert!(!rig.fake.seen("/auth")[0].field("scope").unwrap().contains("calendar"));
    assert_eq!(google.status().account.unwrap().granted, tasks);

    rig.fake.set(|s| s.refused_scope = Some("https://www.googleapis.com/auth/calendar.calendarlist.readonly"));
    google.connect(BOTH, &browser).unwrap();
    let account = google.status().account.unwrap();
    assert_eq!((account.wanted, account.granted), (BOTH, tasks));
}

#[test]
fn keeps_listening_after_wrong_requests_and_answers_with_fixed_pages() {
    let rig = Rig::new();
    let google = rig.google();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let signing = scope.spawn(|| {
            google.connect(BOTH, &move |url| {
                tx.send(url.to_string()).unwrap();
                Ok(())
            })
        });
        let url = reqwest::Url::parse(&rx.recv().unwrap()).unwrap();
        let redirect = url.query_pairs().find(|(k, _)| k == "redirect_uri").unwrap().1.into_owned();
        let port: u16 = redirect.rsplit(':').next().unwrap().parse().unwrap();
        assert_eq!(google.connect(BOTH, &browser), Err(Error::Busy));
        // A connection that never says anything, as browsers open in advance.
        let idle = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert_eq!(get(&format!("{redirect}/?state=wrong&code=stolen")), 400);
        assert_eq!(get(&format!("{redirect}/favicon.ico")), 400);
        assert_eq!(get(&format!("{redirect}/?code=no-state")), 400);
        let posted = fake_browser().post(&redirect).send().unwrap();
        assert_eq!(posted.status().as_u16(), 400);
        assert!(!posted.text().unwrap().contains("stolen"));
        {
            use std::io::{Read, Write};
            let mut long = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let _ = long.write_all(&[b'a'; 70_000]);
            let mut reply = String::new();
            let _ = long.read_to_string(&mut reply);
            assert!(reply.is_empty() || reply.starts_with("HTTP/1.1 400"));
        }
        assert!(rig.fake.seen("/token").is_empty());
        browser(url.as_str()).unwrap();
        assert_eq!(signing.join().unwrap(), Ok(()));
        drop(idle);
    });
}

#[test]
fn denial_cancel_and_time_limit_leave_nothing_behind() {
    let rig = Rig::new();
    let mut google = rig.google();
    rig.fake.set(|s| s.deny = true);
    assert_eq!(google.connect(BOTH, &browser), Err(Error::Denied));
    assert_eq!(google.status().error, Some(Error::Denied.to_string()));

    let waiting = std::thread::scope(|scope| {
        let signing = scope.spawn(|| google.connect(BOTH, &|_| Ok(())));
        while !google.status().connecting {
            std::thread::sleep(Duration::from_millis(5));
        }
        google.cancel_connect();
        assert!(!google.status().connecting);
        signing.join().unwrap()
    });
    assert_eq!(waiting, Err(Error::Cancelled));
    assert_eq!(google.status().error, None);

    google.sign_in_limit = Duration::from_millis(100);
    assert_eq!(google.connect(BOTH, &|_| Ok(())), Err(Error::TimedOut));
    assert!(!google.status().connecting && google.account().unwrap().is_none() && !rig.dir.exists());
}

#[test]
fn an_id_token_for_another_app_is_refused() {
    let rig = Rig::new();
    let google = rig.google();
    rig.fake.set(|s| s.aud = Some("someone-else".into()));
    assert!(matches!(google.connect(BOTH, &browser), Err(Error::Api(ApiError::BadReply(_)))));
    assert!(google.account().unwrap().is_none());
}

#[test]
fn parallel_callers_share_one_refresh() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    assert_eq!(google.access_token("100").unwrap().expose(), "access-token-1");
    assert_eq!(rig.fake.seen("/token").len(), 1);
    // Inside the margin before it runs out counts as expired.
    rig.clock.ahead.store(3600 - MARGIN + 1, Ordering::SeqCst);
    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..8).map(|_| scope.spawn(|| google.access_token("100").unwrap().expose().to_string())).collect();
        for call in calls {
            assert_eq!(call.join().unwrap(), "access-token-2");
        }
    });
    assert_eq!(rig.fake.seen("/token").len(), 2);
}

#[test]
fn a_refused_access_token_is_renewed_once() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    rig.fake.route(|seen| {
        (seen.path == "/tasks/v1/lists").then(|| match seen.header("authorization") {
            Some("Bearer access-token-1") => Reply::error(401, "authError"),
            _ => Reply::json(200, serde_json::json!({"ok": true})),
        })
    });
    let url = format!("{}/lists", google.endpoints().tasks);
    google.authorized("100", Request::new(Method::GET, url)).unwrap();
    assert_eq!(rig.fake.seen("/tasks/v1/lists").len(), 2);
}

#[test]
fn invalid_grant_asks_to_reconnect_and_keeps_the_data() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    Store::create(&rig.dir.join("google")).unwrap().set_value("100", "cursor", Some("7")).unwrap();
    rig.fake.set(|s| s.invalid_grant = true);
    rig.clock.ahead.store(7200, Ordering::SeqCst);
    assert_eq!(google.access_token("100"), Err(Error::NeedsReconnect));
    assert!(google.status().account.unwrap().needs_reconnect);
    let calls = rig.fake.requests();
    assert_eq!(google.access_token("100"), Err(Error::NeedsReconnect));
    assert_eq!(rig.fake.requests(), calls, "a dead token is not tried again");

    rig.fake.set(|s| s.invalid_grant = false);
    google.connect(BOTH, &browser).unwrap();
    assert!(!google.status().account.unwrap().needs_reconnect);
    let store = Store::existing(&rig.dir.join("google")).unwrap().unwrap();
    assert_eq!(store.value("100", "cursor").unwrap().as_deref(), Some("7"));
}

#[test]
fn another_account_is_refused_while_one_is_connected() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    Store::create(&rig.dir.join("google")).unwrap().set_value("100", "cursor", Some("7")).unwrap();
    rig.fake.set(|s| {
        s.sub = "200".into();
        s.email = "bob@example.com".into();
    });
    let error = google.connect(BOTH, &browser).unwrap_err();
    assert_eq!(error.to_string(), "You signed in as bob@example.com. Disconnect ada@example.com first");
    assert_eq!(google.status().error.as_deref(), Some("You signed in as bob@example.com. Disconnect ada@example.com first"));
    let store = Store::existing(&rig.dir.join("google")).unwrap().unwrap();
    assert_eq!(store.account().unwrap().unwrap().sub, "100");
    assert_eq!(store.value("100", "cursor").unwrap().as_deref(), Some("7"));
    assert!(rig.keyring.get(&token_key("100")).unwrap().is_some());
    assert_eq!(rig.keyring.get(&token_key("200")), Ok(None));
    // After a disconnect the other account can sign in, and finds nothing of the first.
    drop(store); // Windows does not delete an open file.
    google.disconnect().unwrap();
    google.connect(BOTH, &browser).unwrap();
    let store = Store::existing(&rig.dir.join("google")).unwrap().unwrap();
    assert_eq!(store.account().unwrap().unwrap().sub, "200");
    assert_eq!(store.value("100", "cursor").unwrap(), None);
}

#[test]
fn disconnect_revokes_and_deletes() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    assert_eq!(google.disconnect().unwrap(), GoogleDisconnected::default());
    assert_eq!(rig.fake.seen("/revoke")[0].field("token"), Some("refresh-token-1"));
    assert_eq!(google.status().account, None);
    assert_eq!(rig.keyring.get(&token_key("100")), Ok(None));
    assert!(!rig.dir.join("google/sync.db").exists());

    google.connect(BOTH, &browser).unwrap();
    rig.fake.set(|s| s.revoke_status = 503);
    let report = google.disconnect().unwrap();
    assert!(report.warning.unwrap().contains(PERMISSIONS));
    assert!(google.account().unwrap().is_none() && !rig.dir.join("google/sync.db").exists());
    assert_eq!(rig.keyring.get(&token_key("100")), Ok(None));
}

#[test]
fn without_a_keyring_the_sign_in_lasts_for_the_session() {
    let rig = Rig::new();
    let google = rig.build(Box::new(Missing), Some(builtin()));
    google.connect(BOTH, &browser).unwrap();
    let account = google.status().account.unwrap();
    assert!(account.session_only && !account.needs_reconnect);
    google.access_token("100").unwrap();

    let restarted = rig.build(Box::new(Missing), Some(builtin()));
    let account = restarted.status().account.unwrap();
    assert!(account.needs_reconnect && !account.session_only);
    assert_eq!(restarted.access_token("100"), Err(Error::NeedsReconnect));
    // Disconnecting still works, and says what it could not do.
    assert!(restarted.disconnect().unwrap().warning.unwrap().contains(PERMISSIONS));
    assert!(restarted.account().unwrap().is_none());
}

#[test]
fn without_a_keyring_the_own_secret_is_reported_as_temporary() {
    let rig = Rig::new();
    let google = rig.build(Box::new(Missing), None);
    google.save_client("my-id", "my-secret").unwrap();
    let status = google.status();
    assert!(status.own_secret_saved && status.own_secret_session_only);
    let restarted = rig.build(Box::new(Missing), None).status();
    assert!(!restarted.own_secret_saved && !restarted.own_secret_session_only);
}

#[test]
fn own_client() {
    let rig = Rig::new();
    let google = rig.build(Box::new(rig.keyring.clone()), None);
    assert_eq!(google.connect(BOTH, &browser), Err(Error::NoClient));
    assert!(google.save_client("has space", "x").is_err());
    google.save_client(" my-id ", "my-secret").unwrap();
    let status = google.status();
    assert_eq!((status.own_client_id.as_str(), status.own_secret_saved), ("my-id", true));
    assert!(!format!("{status:?}").contains("my-secret"));
    google.save_client("my-id", "").unwrap();
    assert!(google.status().own_secret_saved);

    google.connect(BOTH, &browser).unwrap();
    assert_eq!(rig.fake.seen("/token")[0].field("client_secret"), Some("my-secret"));
    assert!(google.save_client("other", "s").is_err() && google.remove_client().is_err());
    google.disconnect().unwrap();
    assert!(google.status().own_secret_saved, "the client stays after a disconnect");

    google.save_client("other", "").unwrap();
    assert!(!google.status().own_secret_saved);
    assert_eq!(rig.keyring.get(&secret_key("my-id")), Ok(None));
    google.connect(BOTH, &browser).unwrap();
    assert_eq!(rig.fake.seen("/token").last().unwrap().field("client_secret"), None);
    google.disconnect().unwrap();
    google.remove_client().unwrap();
    assert_eq!(google.status().own_client_id, "");
}

#[test]
fn backs_off_and_honours_retry_after() {
    let fake = Fake::start();
    let http = Http::new(Endpoints::fake(&fake.base).unwrap());
    let clock = TestClock::default();
    let mut left = 3;
    fake.route(move |seen| {
        Some(match seen.path.as_str() {
            "/busy" if left > 0 => {
                left -= 1;
                let mut reply = Reply::error(429, "rateLimitExceeded");
                if left == 0 {
                    reply.headers.push(("Retry-After", "30".into()));
                }
                reply
            }
            "/busy" => Reply::json(200, serde_json::json!({})),
            "/down" => Reply::error(503, "backendError"),
            "/later" => {
                let mut reply = Reply::error(429, "x");
                reply.headers.push(("Retry-After", "600".into()));
                reply
            }
            "/quota" => Reply::json(403, serde_json::json!({"error": {"errors": [{"reason": "userRateLimitExceeded"}]}})),
            "/huge" => Reply { status: 200, headers: Vec::new(), body: vec![b'x'; super::http::MAX_RESPONSE as usize + 1] },
            "/moved" => Reply { status: 302, headers: vec![("Location", "/busy".into())], body: Vec::new() },
            path => Reply::error(path[1..].parse().unwrap(), "nope"),
        })
    });
    let call = |method: Method, path: &str, retries: u32| {
        let mut request = Request::new(method, format!("{}{path}", fake.base));
        request.retries = retries;
        lock(&clock.slept).clear();
        let result = http.send(&clock, &request).map(|_| ());
        (result, lock(&clock.slept).clone())
    };
    let ms = Duration::from_millis;
    assert_eq!(call(Method::GET, "/busy", 5), (Ok(()), vec![ms(1250), ms(2250), Duration::from_secs(30)]));
    let (result, slept) = call(Method::GET, "/down", 9);
    assert_eq!(result, Err(ApiError::Server { status: 503 }));
    assert_eq!(slept, [1250, 2250, 4250, 8250, 16250, 32250, 64000, 64000, 64000].map(ms));
    assert!(slept.iter().all(|d| *d <= MAX_BACKOFF));
    assert!(call(Method::POST, "/down", 5).1.is_empty(), "a POST that may have worked is not repeated");
    assert_eq!(call(Method::GET, "/later", 5), (Err(ApiError::RateLimited { retry_after: Some(Duration::from_secs(600)) }), vec![]));
    assert_eq!(call(Method::GET, "/quota", 1).1.len(), 1);
    for (path, error) in [
        ("/400", ApiError::Rejected { status: 400, reason: "nope".into() }),
        ("/401", ApiError::Unauthorized),
        ("/404", ApiError::NotFound),
        ("/409", ApiError::Conflict),
        ("/410", ApiError::Gone),
        ("/412", ApiError::PreconditionFailed),
        ("/huge", ApiError::BadReply("too large")),
        ("/moved", ApiError::Rejected { status: 302, reason: String::new() }),
    ] {
        assert_eq!(call(Method::GET, path, 5), (Err(error), vec![]), "{path}");
    }
    let offline = Http::new(Endpoints::fake("http://127.0.0.1:1").unwrap());
    assert!(matches!(offline.send(&clock, &Request::new(Method::GET, "http://127.0.0.1:1/x")), Err(ApiError::Offline)));
}

#[test]
fn errors_and_debug_text_hold_no_secrets() {
    let rig = Rig::new();
    let google = rig.google();
    let mut texts = vec![format!("{:?}", builtin())];
    // Every reply tries to put secrets into the error.
    rig.fake.route(|seen| {
        (seen.path == "/token" || seen.path == "/revoke").then(|| {
            let echo = format!("{} {}", String::from_utf8_lossy(&seen.body), "access-token-9");
            Reply::json(400, serde_json::json!({ "error": echo.clone(), "error_description": echo }))
        })
    });
    let failed = google.connect(BOTH, &browser).unwrap_err();
    texts.extend([format!("{failed} {failed:?}"), format!("{:?}", google.status())]);
    let offline = Http::new(Endpoints::fake("http://127.0.0.1:1").unwrap());
    let request = Request::new(Method::GET, "http://127.0.0.1:1/?token=url-secret");
    texts.push(match offline.send(&SystemClock, &request) {
        Err(e) => format!("{e} {e:?}"),
        Ok(_) => unreachable!(),
    });
    for text in texts {
        for secret in ["builtin-secret", "code-1", "access-token", "refresh-token", "url-secret"] {
            assert!(!text.contains(secret), "{secret} in: {text}");
        }
    }
}

#[test]
fn only_a_loopback_fake_is_accepted() {
    for good in ["http://127.0.0.1:8080", "http://127.0.0.1:8080/", "http://[::1]:9"] {
        assert!(Endpoints::fake(good).is_ok(), "{good}");
    }
    for bad in [
        "https://127.0.0.1:8080",
        "http://example.com:80",
        "http://localhost:8080",
        "http://127.0.0.1.example.com:8080",
        "http://127.0.0.1@example.com:8080",
        "http://10.0.0.1:8080",
        "http://127.0.0.1",
        "http://127.0.0.1:8080/path",
        "",
    ] {
        assert!(Endpoints::fake(bad).is_err(), "{bad}");
    }
}

#[test]
fn the_real_https_client_can_be_built() {
    // The fake server is plain HTTP and would not notice a missing TLS provider.
    Http::new(Endpoints::google()).client().unwrap();
}

/// Waits for something done on another thread.
fn eventually(what: &str, done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{what} did not happen");
}

/// Long enough for a background revoke to have arrived if one had been started.
fn settle() {
    std::thread::sleep(Duration::from_millis(300));
}

fn revoked(rig: &Rig) -> Vec<String> {
    rig.fake.seen("/revoke").iter().map(|s| s.field("token").unwrap_or_default().to_string()).collect()
}

/// A keyring that stops taking new values when told to.
#[derive(Clone, Default)]
struct Failing(Shared, Arc<AtomicBool>);

impl TokenStore for Failing {
    fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
        self.0.get(key)
    }
    fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable> {
        if self.1.load(Ordering::SeqCst) {
            return Err(Unavailable);
        }
        self.0.set(key, value)
    }
    fn delete(&self, key: &str) -> Result<(), Unavailable> {
        self.0.delete(key)
    }
}

#[test]
fn without_a_keyring_the_secret_can_be_entered_again_and_data_is_kept() {
    let rig = Rig::new();
    let google = rig.build(Box::new(Missing), None);
    google.save_client("my-id", "my-secret").unwrap();
    google.connect(BOTH, &browser).unwrap();
    Store::create(&rig.dir.join("google")).unwrap().set_value("100", "cursor", Some("7")).unwrap();

    let restarted = rig.build(Box::new(Missing), None);
    let status = restarted.status();
    assert!(!status.own_secret_saved);
    let account = status.account.unwrap();
    assert!(account.needs_reconnect && !account.uses_builtin && account.client_id == "my-id");
    assert!(restarted.save_client("other-id", "s").is_err());
    assert!(restarted.remove_client().is_err());
    restarted.save_client("my-id", "new-secret").unwrap();
    restarted.connect(BOTH, &browser).unwrap();
    assert_eq!(rig.fake.seen("/token").last().unwrap().field("client_secret"), Some("new-secret"));
    assert!(!restarted.status().account.unwrap().needs_reconnect);
    let store = Store::existing(&rig.dir.join("google")).unwrap().unwrap();
    assert_eq!(store.value("100", "cursor").unwrap().as_deref(), Some("7"));

    // A lost setting: only the sign-in's own ID is taken back.
    rig.settings.set_own_client("", false).unwrap();
    assert!(restarted.save_client("other-id", "s").is_err());
    restarted.save_client("my-id", "new-secret").unwrap();
}

#[test]
fn the_builtin_client_of_a_signed_in_account_cannot_be_taken_over() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    assert!(google.status().account.unwrap().uses_builtin);
    assert!(google.save_client("builtin-id", "s").is_err());
}

#[test]
fn unreadable_data_can_only_be_removed() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    for name in ["sync.db-wal", "sync.db-shm"] {
        let _ = std::fs::remove_file(rig.dir.join("google").join(name));
    }
    std::fs::write(rig.dir.join("google/sync.db"), b"this is not a database, not at all").unwrap();
    let status = google.status();
    assert!(status.unreadable && status.account.is_none() && status.error.is_some());
    let warning = google.disconnect().unwrap().warning.unwrap();
    assert!(warning.contains(PERMISSIONS) && warning.contains("keyring"));
    assert_eq!(google.status(), GoogleStatus { builtin_client: true, ..Default::default() });
}

#[test]
fn a_wrong_client_is_named_and_does_not_ask_to_reconnect() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    rig.clock.ahead.store(7200, Ordering::SeqCst);
    for (status, error, description) in [(401, "invalid_client", ""), (400, "invalid_client", ""), (400, "invalid_request", "client_secret is missing.")] {
        rig.fake.route(move |seen| {
            (seen.path == "/token").then(|| Reply::json(status, serde_json::json!({"error": error, "error_description": description})))
        });
        let failed = google.access_token("100").unwrap_err();
        assert_eq!(failed, Error::Api(ApiError::InvalidClient));
        assert!(failed.to_string().contains("client ID and secret"));
        assert!(!google.status().account.unwrap().needs_reconnect);
        assert_eq!(google.connect(BOTH, &browser), Err(Error::Api(ApiError::InvalidClient)));
    }
}

#[test]
fn large_cookies_do_not_break_the_callback() {
    let rig = Rig::new();
    let google = rig.google();
    google
        .connect(BOTH, &|url| {
            let url = url.to_string();
            std::thread::spawn(move || {
                // Stop at the fake's consent page and go back to NoteDeck with a big cookie.
                // `fake_browser` first: it installs the TLS provider any client needs.
                let browser = fake_browser();
                let consent = reqwest::blocking::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
                let reply = consent.get(url).send().unwrap();
                let back = reply.headers()["location"].to_str().unwrap().to_string();
                let cookie = format!("big={}", "c".repeat(40_000));
                let _ = browser.get(back).header("cookie", cookie).send();
            });
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_code_is_sent_once_and_a_refresh_is_repeated() {
    let rig = Rig::new();
    let google = rig.google();
    let down = Arc::new(AtomicBool::new(true));
    let is_down = down.clone();
    rig.fake.route(move |seen| (seen.path == "/token" && is_down.load(Ordering::SeqCst)).then(|| Reply::error(503, "backendError")));
    assert_eq!(google.connect(BOTH, &browser), Err(Error::Api(ApiError::Server { status: 503 })));
    assert_eq!(rig.fake.seen("/token").len(), 1);
    down.store(false, Ordering::SeqCst);
    google.connect(BOTH, &browser).unwrap();
    rig.clock.ahead.store(7200, Ordering::SeqCst);
    down.store(true, Ordering::SeqCst);
    assert!(google.access_token("100").is_err());
    assert_eq!(rig.fake.seen("/token").len(), 2 + 3);
}

/// Sign in, holding the code exchange until `during` has run.
fn during_exchange(rig: &Rig, google: &Google, during: impl FnOnce()) -> Result<(), Error> {
    let (at_tx, at_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    rig.fake.route(move |seen| {
        if seen.path == "/token" {
            let _ = at_tx.send(());
            let _ = go_rx.recv_timeout(Duration::from_secs(10));
        }
        None
    });
    std::thread::scope(|scope| {
        let signing = scope.spawn(|| google.connect(BOTH, &browser));
        at_rx.recv().unwrap();
        during();
        go_tx.send(()).unwrap();
        signing.join().unwrap()
    })
}

#[test]
fn a_token_that_arrives_after_cancel_is_withdrawn() {
    let rig = Rig::new();
    let google = rig.google();
    assert_eq!(during_exchange(&rig, &google, || google.cancel_connect()), Err(Error::Cancelled));
    eventually("the revoke", || revoked(&rig) == ["refresh-token-1"]);
    assert_eq!(rig.keyring.get(&token_key("100")), Ok(None));
    assert!(google.account().unwrap().is_none());
}

#[test]
fn a_dropped_token_of_the_signed_in_account_is_never_revoked() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    assert_eq!(during_exchange(&rig, &google, || google.cancel_connect()), Err(Error::Cancelled));
    settle();
    assert!(revoked(&rig).is_empty());
    assert_eq!(rig.keyring.get(&token_key("100")), Ok(Some(Secret::new("refresh-token-1"))));
}

fn break_account_writes(rig: &Rig) {
    drop(Store::create(&rig.dir.join("google")).unwrap());
    rusqlite::Connection::open(rig.dir.join("google/sync.db"))
        .unwrap()
        .execute_batch("CREATE TRIGGER broken BEFORE INSERT ON account BEGIN SELECT RAISE(ABORT, 'broken'); END;")
        .unwrap();
}

#[test]
fn a_sign_in_that_cannot_be_stored_leaves_nothing() {
    let rig = Rig::new();
    let google = rig.google();
    break_account_writes(&rig);
    assert!(google.connect(BOTH, &browser).is_err());
    eventually("the revoke", || revoked(&rig) == ["refresh-token-1"]);
    assert_eq!(rig.keyring.get(&token_key("100")), Ok(None));
    assert_eq!(google.access_token("100"), Err(Error::NotConnected));
}

#[test]
fn a_refused_account_has_only_its_own_new_token_withdrawn() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    google.connect(BOTH, &browser).unwrap();
    settle();
    assert!(revoked(&rig).is_empty(), "the same account keeps its grant");
    rig.fake.set(|s| s.sub = "200".into());
    assert!(google.connect(BOTH, &browser).is_err());
    eventually("the revoke", || revoked(&rig) == ["refresh-token-3"]);
    assert!(rig.keyring.get(&token_key("100")).unwrap().is_some());
}

#[test]
fn a_keyring_that_refuses_the_new_token_loses_the_old_one() {
    let rig = Rig::new();
    let keyring = Failing::default();
    let google = rig.build(Box::new(keyring.clone()), Some(builtin()));
    google.connect(BOTH, &browser).unwrap();
    assert!(keyring.0.get(&token_key("100")).unwrap().is_some());
    keyring.1.store(true, Ordering::SeqCst);
    google.connect(BOTH, &browser).unwrap();
    assert_eq!(keyring.0.get(&token_key("100")), Ok(None));
    assert!(google.status().account.unwrap().session_only);
}

#[test]
fn a_grant_that_is_already_gone_counts_as_revoked() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    rig.fake.set(|s| s.revoke_status = 400);
    assert_eq!(google.disconnect().unwrap(), GoogleDisconnected::default());
}

#[test]
fn a_request_is_only_sent_for_the_account_it_was_made_for() {
    let rig = Rig::new();
    let google = rig.google();
    google.connect(BOTH, &browser).unwrap();
    let url = format!("{}/lists", google.endpoints().tasks);
    let request = || Request::new(Method::GET, url.clone());
    rig.fake.route(|seen| {
        (seen.path == "/tasks/v1/lists").then(|| {
            let mut reply = Reply::json(200, serde_json::json!({}));
            reply.headers.push(("ETag", "\"v1\"".into()));
            reply
        })
    });
    assert_eq!(google.authorized("100", request()).unwrap().etag.as_deref(), Some("\"v1\""));
    assert_eq!(google.authorized("200", request()).err(), Some(Error::OtherAccount));
    assert_eq!(rig.fake.seen("/tasks/v1/lists").len(), 1);

    // The account changes while the request is under way: the retry does not go out.
    let dir = rig.dir.join("google");
    rig.fake.route(move |seen| {
        (seen.path == "/tasks/v1/lists").then(|| {
            let mut store = Store::create(&dir).unwrap();
            let mut account = store.account().unwrap().unwrap();
            account.sub = "200".into();
            store.set_account(&account).unwrap();
            Reply::error(401, "authError")
        })
    });
    assert_eq!(google.authorized("100", request()).err(), Some(Error::OtherAccount));
    assert_eq!(rig.fake.seen("/tasks/v1/lists").len(), 2);
}

#[test]
fn a_missing_client_is_not_recorded_as_a_dead_sign_in() {
    let rig = Rig::new();
    rig.google().connect(BOTH, &browser).unwrap();
    let without = rig.build(Box::new(rig.keyring.clone()), None);
    assert_eq!(without.access_token("100"), Err(Error::NeedsReconnect));
    assert!(without.status().account.unwrap().needs_reconnect);
    assert_eq!(rig.google().access_token("100").unwrap().expose(), "access-token-2");
}

#[test]
fn a_fake_server_has_its_own_data_folder() {
    assert_ne!(folder(true), folder(false));
    assert_eq!(folder(false), "google");
}
