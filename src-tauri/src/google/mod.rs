//! Optional Google Tasks and Calendar sync: sign-in, and the commands behind Settings › Google.
//!
//! Every network and keyring call is made here in Rust, off the main thread; the UI never sees
//! a token or secret. While nobody is connected, NoteDeck makes no such call on its own.

#[cfg(test)]
pub(crate) mod fake;
pub mod http;
pub mod oauth;
pub mod secrets;
pub mod store;
mod sync_store;
mod tasks_api;
pub mod tasks_sync;
pub mod tasks_ops;
pub mod engine;
pub mod commands;
mod calendar_api;
mod cal_queue;
mod cal_store;
mod cal_time;
mod cal_write;
mod calendar_sync;
mod calendar_view;
mod html_text;
pub mod cal_commands;
pub use sync_store::{follow_moved, follow_outside};
pub use calendar_view::local_offset;

/// The stored events that can be due for a reminder. Local files only; none without an account
/// that may use Calendar.
pub fn upcoming_events(google: &Google, now: i64, offset: calendar_view::Offsets) -> Result<Vec<crate::reminders::Upcoming>, String> {
    let Some(account) = google.account().map_err(|e| e.to_string())? else { return Ok(Vec::new()) };
    if !oauth::granted(&account.scope).calendar {
        return Ok(Vec::new());
    }
    match store::Store::existing(google.dir())? {
        Some(s) => calendar_view::upcoming(&s, &account.sub, now, offset),
        None => Ok(Vec::new()),
    }
}
#[cfg(test)]
mod calendar_tests;
#[cfg(test)]
mod calendar_write_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use notedeck_types::google::{GoogleAccount, GoogleDisconnected, GoogleParts, GoogleStatus};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

use crate::state::AppState;
use http::{ApiError, Clock, Endpoints, Http, Request, Response, SystemClock};
use oauth::ClientCreds;
use secrets::{Secret, Secrets};
use store::{Account, Store};

/// The key under which each sign-in leaves a random value in `sync.db`.
pub const GENERATION: &str = "generation";
/// Refresh an access token this long before it runs out.
const MARGIN: u64 = 60;
const PERMISSIONS: &str = "https://myaccount.google.com/permissions";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    NotConnected,
    NeedsReconnect,
    NoClient,
    /// The caller works for an account that is not the signed-in one any more.
    OtherAccount,
    Keyring,
    Busy,
    Cancelled,
    TimedOut,
    Denied,
    Api(ApiError),
    Other(String),
}

impl From<ApiError> for Error {
    fn from(e: ApiError) -> Self {
        Error::Api(e)
    }
}

impl From<String> for Error {
    fn from(e: String) -> Self {
        Error::Other(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::NotConnected => f.write_str("Not signed in to Google"),
            Error::NeedsReconnect => f.write_str("Sign in to Google again"),
            Error::NoClient => f.write_str("This build of NoteDeck needs your own Google client ID (under Advanced)"),
            Error::OtherAccount => f.write_str("Another Google account is signed in now"),
            Error::Keyring => f.write_str("The system keyring can't be read. Unlock it and try again"),
            Error::Busy => f.write_str("A sign-in is already waiting for the browser"),
            Error::Cancelled => f.write_str("Sign-in cancelled"),
            Error::TimedOut => f.write_str("The sign-in was not finished in time"),
            Error::Denied => f.write_str("Google access was not allowed in the browser"),
            Error::Api(e) => e.fmt(f),
            Error::Other(e) => f.write_str(e),
        }
    }
}

/// The part of the app's settings the sign-in uses.
pub trait ClientSettings: Send + Sync {
    /// (own client ID, its secret is in the keyring)
    fn own_client(&self) -> (String, bool);
    fn set_own_client(&self, id: &str, secret_saved: bool) -> Result<(), String>;
}

/// The clock of a request that must stop once `go` says no.
struct While<'a> {
    clock: &'a dyn Clock,
    go: &'a dyn Fn() -> bool,
}

impl Clock for While<'_> {
    fn now(&self) -> u64 {
        self.clock.now()
    }
    fn sleep(&self, time: Duration) {
        self.clock.pause(time, self.go);
    }
    fn jitter(&self) -> Duration {
        self.clock.jitter()
    }
    fn cancelled(&self) -> bool {
        !(self.go)()
    }
}

struct Access {
    sub: String,
    token: Secret,
    expires: u64,
}

pub struct Google {
    dir: PathBuf,
    // Shared with the threads that withdraw dropped tokens.
    http: Arc<Http>,
    clock: Arc<dyn Clock + Send + Sync>,
    secrets: Secrets,
    settings: Box<dyn ClientSettings>,
    builtin: Option<ClientCreds>,
    /// The access token. Also held while the account changes, so that a refresh, the end of a
    /// sign-in and a disconnect can't overlap.
    auth: Mutex<Option<Access>>,
    /// Held around every write the sync makes, so that none follows a disconnect. Never held
    /// during a network call.
    data: Mutex<()>,
    /// When this run of NoteDeck began: each list is read whole once after it.
    born: u64,
    /// Moves on when the account is connected or disconnected.
    epoch: AtomicU64,
    /// The cancel flag of the sign-in that is waiting.
    signing_in: Mutex<Option<Arc<AtomicBool>>>,
    last_error: Mutex<Option<String>>,
    sign_in_limit: Duration,
    changed: Box<dyn Fn() + Send + Sync>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn token_key(sub: &str) -> String {
    format!("refresh-token:{sub}")
}

fn secret_key(client_id: &str) -> String {
    format!("client-secret:{client_id}")
}

/// NoteDeck's own client, set when the app is built. Forks build without it.
fn builtin_client() -> Option<ClientCreds> {
    let id = option_env!("NOTEDECK_GOOGLE_CLIENT_ID").filter(|s| !s.is_empty())?;
    let secret = option_env!("NOTEDECK_GOOGLE_CLIENT_SECRET").filter(|s| !s.is_empty());
    Some(ClientCreds { id: id.into(), secret: secret.map(Secret::new) })
}

impl Google {
    pub fn new(
        dir: PathBuf,
        endpoints: Endpoints,
        clock: Box<dyn Clock + Send + Sync>,
        secrets: Secrets,
        settings: Box<dyn ClientSettings>,
        builtin: Option<ClientCreds>,
        changed: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        let born = clock.now();
        Google {
            born,
            dir,
            http: Arc::new(Http::new(endpoints)),
            clock: clock.into(),
            secrets,
            settings,
            builtin,
            auth: Mutex::new(None),
            data: Mutex::new(()),
            epoch: AtomicU64::new(0),
            signing_in: Mutex::new(None),
            last_error: Mutex::new(None),
            sign_in_limit: oauth::SIGN_IN_LIMIT,
            changed,
        }
    }

    /// The signed-in account, without touching the network or the keyring.
    pub fn account(&self) -> Result<Option<Account>, Error> {
        match Store::existing(&self.dir)? {
            Some(s) => Ok(s.account()?),
            None => Ok(None),
        }
    }

    /// Reads only local files and memory.
    pub fn status(&self) -> GoogleStatus {
        let (own_id, secret_saved) = self.settings.own_client();
        let mut error = lock(&self.last_error).clone();
        let mut unreadable = false;
        let account = self.account().unwrap_or_else(|e| {
            error = Some(e.to_string());
            unreadable = true;
            None
        });
        let account = account.map(|a| {
            let in_session = self.secrets.in_session(&token_key(&a.sub));
            let builtin = self.builtin.as_ref().is_some_and(|b| b.id == a.client_id);
            let known_client = a.client_id == own_id || builtin;
            GoogleAccount {
                granted: oauth::granted(&a.scope),
                session_only: !a.persisted && in_session,
                needs_reconnect: a.reconnect || (!a.persisted && !in_session) || !known_client,
                email: a.email,
                wanted: a.wanted,
                uses_builtin: builtin && a.client_id != own_id,
                client_id: a.client_id,
            }
        });
        GoogleStatus {
            waiting: 0,
            calendar_blocked: 0,
            builtin_client: self.builtin.is_some(),
            own_secret_saved: !own_id.is_empty() && (secret_saved || self.secrets.in_session(&secret_key(&own_id))),
            own_secret_session_only: !own_id.is_empty() && self.secrets.in_session(&secret_key(&own_id)),
            own_client_id: own_id,
            connecting: lock(&self.signing_in).is_some(),
            unreadable,
            account,
            error,
        }
    }

    /// The client with this ID, if NoteDeck still has it.
    fn client(&self, id: &str) -> Result<Option<ClientCreds>, Error> {
        let (own_id, secret_saved) = self.settings.own_client();
        if !id.is_empty() && id == own_id {
            let key = secret_key(id);
            let secret = if secret_saved || self.secrets.in_session(&key) { self.secrets.get(&key).map_err(|_| Error::Keyring)? } else { None };
            return Ok(Some(ClientCreds { id: own_id, secret }));
        }
        Ok(self.builtin.clone().filter(|b| b.id == id))
    }

    /// Sign in through the browser. Blocks until it is done, refused, cancelled or too late.
    pub fn connect(&self, parts: GoogleParts, open_browser: &dyn Fn(&str) -> Result<(), String>) -> Result<(), Error> {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut slot = lock(&self.signing_in);
            if slot.is_some() {
                return Err(Error::Busy);
            }
            *slot = Some(cancel.clone());
        }
        *lock(&self.last_error) = None;
        (self.changed)();
        let result = self.sign_in(parts, &cancel, open_browser);
        {
            let mut slot = lock(&self.signing_in);
            // After a cancel another sign-in may have taken the place.
            if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
                *slot = None;
            }
        }
        if let Err(e) = &result {
            if *e != Error::Cancelled {
                *lock(&self.last_error) = Some(e.to_string());
            }
        }
        (self.changed)();
        result
    }

    fn sign_in(&self, parts: GoogleParts, cancel: &AtomicBool, open_browser: &dyn Fn(&str) -> Result<(), String>) -> Result<(), Error> {
        if !parts.tasks && !parts.calendar {
            return Err(Error::Other("Choose Tasks, Calendar or both".into()));
        }
        let (own_id, _) = self.settings.own_client();
        let id = if own_id.is_empty() { self.builtin.as_ref().map(|b| b.id.clone()) } else { Some(own_id) };
        let client = self.client(&id.ok_or(Error::NoClient)?)?.ok_or(Error::NoClient)?;
        // A data folder that can't be used is better found before the user goes to the browser.
        self.account()?;
        let signed = oauth::sign_in(&self.http, &*self.clock, &client, parts, cancel, self.sign_in_limit, open_browser, &|token| {
            self.drop_token(token, None, cancel);
        })?;

        let mut auth = lock(&self.auth);
        if cancel.load(Ordering::SeqCst) {
            self.drop_token(signed.refresh, Some(&signed.sub), cancel);
            return Err(Error::Cancelled);
        }
        if let Err(e) = self.keep(&signed, parts, client.id) {
            self.drop_token(signed.refresh, Some(&signed.sub), cancel);
            return Err(e);
        }
        *auth = Some(Access { sub: signed.sub, token: signed.access, expires: signed.expires });
        Ok(())
    }

    /// Store a finished sign-in. Another account than the signed-in one is refused, and
    /// nothing changes. When it can't be stored, no keyring entry is left that no stored
    /// account would use.
    fn keep(&self, signed: &oauth::SignedIn, wanted: GoogleParts, client_id: String) -> Result<(), Error> {
        let _data = lock(&self.data);
        let mut store = Store::create(&self.dir)?;
        let previous = store.account()?;
        if let Some(kept) = previous.as_ref().filter(|p| p.sub != signed.sub) {
            let name = |email: &str| if email.is_empty() { "another account".to_string() } else { email.to_string() };
            return Err(Error::Other(format!("You signed in as {}. Disconnect {} first", name(&signed.email), name(&kept.email))));
        }
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let key = token_key(&signed.sub);
        let persisted = self.secrets.put(&key, &signed.refresh);
        let account = Account {
            sub: signed.sub.clone(),
            email: signed.email.clone(),
            scope: signed.scope.clone(),
            wanted,
            client_id,
            persisted,
            reconnect: false,
        };
        // Another NoteDeck's running sync tells by this that the data is not the one it read.
        let marked = store.set_value(&signed.sub, GENERATION, Some(&uuid::Uuid::new_v4().to_string()));
        if let Err(e) = marked.and_then(|()| store.set_account(&account)) {
            match previous.filter(|p| p.sub == signed.sub) {
                None => drop(self.secrets.remove(&key)),
                // The stored account says it has nothing in the keyring.
                Some(p) if !p.persisted && persisted => self.secrets.hold_for_session(&key, &signed.refresh),
                Some(_) => {}
            }
            return Err(e.into());
        }
        // Nothing of an account that was signed in once stays behind.
        store.purge_others(&signed.sub)?;
        Ok(())
    }

    /// Withdraw a token that was issued and then not used, unless that would also end a
    /// sign-in that stays: Google withdraws the whole grant of a user, not one token. `sub`:
    /// the token's account, if known.
    fn drop_token(&self, token: Secret, sub: Option<&str>, own: &AtomicBool) {
        let stays = match self.account() {
            Ok(None) => false,
            Ok(Some(a)) => sub.is_none_or(|s| a.sub == s),
            // Unknown: better to leave a grant than to end a sign-in.
            Err(_) => true,
        };
        // A newer sign-in may be about to get the same user's grant.
        let newer = lock(&self.signing_in).as_ref().is_some_and(|c| !std::ptr::eq(Arc::as_ptr(c), own));
        if !stays && !newer {
            self.revoke_later(token);
        }
    }

    /// Best effort, on its own thread: nobody waits for it.
    fn revoke_later(&self, token: Secret) {
        let (http, clock) = (self.http.clone(), self.clock.clone());
        std::thread::spawn(move || {
            let _ = oauth::revoke(&http, &*clock, &token);
        });
    }

    /// Stop waiting for the browser.
    pub fn cancel_connect(&self) {
        if let Some(cancel) = lock(&self.signing_in).take() {
            cancel.store(true, Ordering::SeqCst);
            (self.changed)();
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    pub fn born(&self) -> u64 {
        self.born
    }

    pub fn now(&self) -> u64 {
        self.clock.now()
    }

    pub fn generation(&self, sub: &str) -> Result<String, Error> {
        let Some(store) = Store::existing(&self.dir)? else { return Err(Error::NotConnected) };
        Ok(store.value(sub, GENERATION)?.unwrap_or_default())
    }

    /// Run `work` on the stored data if `sub` is still the account, connected since `epoch`.
    /// Nothing is created: after a disconnect there is no `sync.db` to write to.
    pub fn gated<T>(&self, sub: &str, epoch: u64, generation: &str, work: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, Error> {
        let _data = lock(&self.data);
        if self.epoch() != epoch {
            return Err(Error::OtherAccount);
        }
        let Some(mut store) = Store::existing(&self.dir)? else { return Err(Error::NotConnected) };
        match store.account()? {
            Some(a) if a.sub == sub && store.value(sub, GENERATION)?.unwrap_or_default() == generation => Ok(work(&mut store)?),
            _ => Err(Error::OtherAccount),
        }
    }

    /// Tell the windows that something about Google changed.
    pub fn notify(&self) {
        (self.changed)();
    }

    /// An access token of the account `sub` that is good for at least a minute. Callers that arrive while one is
    /// being fetched wait for it, so only one refresh is made.
    pub fn access_token(&self, sub: &str) -> Result<Secret, Error> {
        let mut auth = lock(&self.auth);
        let Some(mut store) = Store::existing(&self.dir)? else { return Err(Error::NotConnected) };
        let mut account = store.account()?.ok_or(Error::NotConnected)?;
        if account.sub != sub {
            return Err(Error::OtherAccount);
        }
        if account.reconnect {
            return Err(Error::NeedsReconnect);
        }
        if let Some(a) = auth.as_ref().filter(|a| a.sub == account.sub && a.expires > self.clock.now() + MARGIN) {
            return Ok(a.token.clone());
        }
        // A sign-in kept for one session is gone after it: don't ask the keyring about it.
        if !account.persisted && !self.secrets.in_session(&token_key(&account.sub)) {
            return Err(Error::NeedsReconnect);
        }
        // A client that is missing (a lost setting, a build without its own) says nothing about
        // the sign-in, so that is not recorded: it works again when the client is back.
        let client = self.client(&account.client_id)?.ok_or(Error::NeedsReconnect)?;
        let token = self.secrets.get(&token_key(&account.sub)).map_err(|_| Error::Keyring)?;
        let refreshed = match token {
            // A disconnect must not wait for this refresh's pauses.
            Some(token) => {
                let epoch = self.epoch();
                let go = || self.epoch() == epoch;
                oauth::refresh(&self.http, &While { clock: &*self.clock, go: &go }, &client, &token)
            }
            None => Err(ApiError::InvalidGrant),
        };
        match refreshed {
            Ok(new) => {
                if let Some(scope) = new.scope.filter(|s| *s != account.scope) {
                    account.scope = scope;
                    store.set_account(&account)?;
                    (self.changed)();
                }
                *auth = Some(Access { sub: account.sub, token: new.access.clone(), expires: new.expires });
                Ok(new.access)
            }
            Err(ApiError::InvalidGrant) => {
                // Everything is kept, so that signing in again carries on where it was.
                account.reconnect = true;
                store.set_account(&account)?;
                *auth = None;
                (self.changed)();
                Err(Error::NeedsReconnect)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Send an API request for the account `sub`; a refused access token is renewed once.
    /// Fails with `OtherAccount` rather than sending it as somebody else.
    #[cfg(test)]
    pub fn authorized(&self, sub: &str, request: Request) -> Result<Response, Error> {
        self.authorized_while(sub, request, &|| true)
    }

    /// `authorized`, sent (also again, after a pause) only while `go` says so.
    pub fn authorized_while(&self, sub: &str, mut request: Request, go: &dyn Fn() -> bool) -> Result<Response, Error> {
        let clock = While { clock: &*self.clock, go };
        let token = self.access_token(sub)?;
        request.bearer = Some(token.clone());
        match self.http.send(&clock, &request) {
            Err(ApiError::Unauthorized) => {
                {
                    let mut auth = lock(&self.auth);
                    // Another caller may have renewed it already.
                    if auth.as_ref().is_some_and(|a| a.token == token) {
                        *auth = None;
                    }
                }
                request.bearer = Some(self.access_token(sub)?);
                if !go() {
                    return Err(Error::OtherAccount);
                }
                Ok(self.http.send(&clock, &request)?)
            }
            other => Ok(other?),
        }
    }

    /// Where the APIs are.
    pub fn endpoints(&self) -> &Endpoints {
        &self.http.endpoints
    }

    /// The private folder holding `sync.db`.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Whether an account may be signed in: the file of the Google data is there. No more than
    /// one look at the disk, for the threads that sleep while nobody is connected.
    pub fn has_data(&self) -> bool {
        store::Store::file_in(&self.dir).exists()
    }

    /// Revoke, then delete the Google data and the token. What is local goes even when Google
    /// can't be told; the result then says what is left to do.
    pub fn disconnect(&self) -> Result<GoogleDisconnected, Error> {
        self.cancel_connect();
        // At once, so that pauses of running requests end and `auth` comes free.
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut auth = lock(&self.auth);
        // Data that can't be read (damaged, or from a newer version) must still be removable.
        let account = self.account();
        let mut warnings = Vec::new();
        let not_revoked = || format!("Google could not be told to withdraw the access. Remove NoteDeck yourself at {PERMISSIONS}");
        match &account {
            Ok(Some(a)) => {
                let key = token_key(&a.sub);
                let revoked = match self.secrets.get(&key) {
                    Ok(Some(token)) => oauth::revoke(&self.http, &*self.clock, &token).is_ok(),
                    _ => false,
                };
                if !revoked {
                    warnings.push(not_revoked());
                }
                if self.secrets.remove(&key).is_err() && a.persisted {
                    warnings.push("The old sign-in may still be in your system keyring".into());
                }
            }
            Ok(None) => {}
            // Without the account there is no telling which keyring entry is its.
            Err(_) => {
                warnings.push(not_revoked());
                warnings.push("An entry may remain in your system keyring".into());
            }
        }
        *auth = None;
        {
            let _data = lock(&self.data);
            self.epoch.fetch_add(1, Ordering::SeqCst);
            Store::delete(&self.dir)?;
        }
        *lock(&self.last_error) = None;
        (self.changed)();
        Ok(GoogleDisconnected { warning: (!warnings.is_empty()).then(|| warnings.join(". ")) })
    }

    /// An empty `secret` keeps the saved one when the ID stays the same. While an account is
    /// signed in, only the secret of its own client can be replaced.
    pub fn save_client(&self, id: &str, secret: &str) -> Result<(), Error> {
        let (id, secret) = (id.trim(), secret.trim());
        if id.is_empty() || id.len() > 256 || !id.chars().all(|c| c.is_ascii_graphic()) {
            return Err(Error::Other("Enter the client ID as Google shows it".into()));
        }
        let _auth = lock(&self.auth);
        if lock(&self.signing_in).is_some() {
            return Err(Error::Busy);
        }
        let (old, old_saved) = self.settings.own_client();
        if let Some(a) = self.account()? {
            // The token is tied to its client, so the ID can't change under it.
            let builtin = old != id && self.builtin.as_ref().is_some_and(|b| b.id == id);
            if a.client_id != id || builtin {
                return Err(Error::Other("Disconnect from Google before changing the client ID".into()));
            }
        }
        if !old.is_empty() && old != id {
            let _ = self.secrets.remove(&secret_key(&old));
        }
        let saved = if secret.is_empty() { old == id && old_saved } else { self.secrets.put(&secret_key(id), &Secret::new(secret)) };
        self.settings.set_own_client(id, saved)?;
        *lock(&self.last_error) = None;
        (self.changed)();
        Ok(())
    }

    pub fn remove_client(&self) -> Result<(), Error> {
        let _auth = lock(&self.auth);
        if lock(&self.signing_in).is_some() {
            return Err(Error::Busy);
        }
        if self.account()?.is_some() {
            return Err(Error::Other("Disconnect from Google before removing the client".into()));
        }
        let (old, saved) = self.settings.own_client();
        if !old.is_empty() && self.secrets.remove(&secret_key(&old)).is_err() && saved {
            return Err(Error::Keyring);
        }
        self.settings.set_own_client("", false)?;
        *lock(&self.last_error) = None;
        (self.changed)();
        Ok(())
    }
}

// ------------------------------------------------------------------ the app

struct AppSettings(AppHandle);

impl ClientSettings for AppSettings {
    fn own_client(&self) -> (String, bool) {
        let st = self.0.state::<AppState>();
        let c = lock(&st.config);
        (c.google_client_id.clone(), c.google_client_secret_saved)
    }

    fn set_own_client(&self, id: &str, secret_saved: bool) -> Result<(), String> {
        let st = self.0.state::<AppState>();
        {
            let mut c = lock(&st.config);
            c.google_client_id = id.into();
            c.google_client_secret_saved = secret_saved;
        }
        st.save_config()
    }
}

/// Managed state. `Err` only in a debug build with a bad `NOTEDECK_GOOGLE_FAKE`: it must not
/// quietly turn to the real Google then.
pub struct Managed(Result<Arc<Google>, String>);

impl Managed {
    pub(super) fn get(&self) -> Result<Arc<Google>, String> {
        self.0.clone()
    }
}

/// The address of the fake server, in debug builds that were given one.
#[cfg(debug_assertions)]
fn fake_server() -> Option<String> {
    std::env::var("NOTEDECK_GOOGLE_FAKE").ok().filter(|s| !s.is_empty())
}

/// The data folder. A fake server's data never mixes with the real account's.
fn folder(fake: bool) -> &'static str {
    if fake { "google-fake" } else { "google" }
}

/// Set up the state. No network or keyring call is made here.
pub fn init(app: &AppHandle) -> Result<Managed, String> {
    #[allow(unused_mut)]
    let mut fake = false;
    #[allow(unused_mut)]
    let mut endpoints = Ok(Endpoints::google());
    #[allow(unused_mut)]
    let mut builtin = builtin_client();
    #[allow(unused_mut)]
    let mut keeper: Box<dyn secrets::TokenStore> =
        Box::new(secrets::Timed::new(Arc::new(secrets::KeyringStore::system()), secrets::KEYRING_LIMIT));
    // With a fake server the real keyring is never touched.
    #[cfg(debug_assertions)]
    if let Some(base) = fake_server() {
        endpoints = Endpoints::fake(&base);
        builtin = Some(ClientCreds { id: "fake-client".into(), secret: Some(Secret::new("fake-client-secret")) });
        keeper = Box::new(secrets::MemoryStore::default());
        fake = true;
    }
    let dir = crate::state::AppDirs::of(app)?.data.join(folder(fake));
    let _ = app.state::<AppState>().google_data.set(dir.clone());
    let handle = app.clone();
    let settings = Box::new(AppSettings(app.clone()));
    Ok(Managed(endpoints.map(|endpoints| {
        Arc::new(Google::new(
            dir,
            endpoints,
            Box::new(SystemClock),
            Secrets::new(keeper),
            settings,
            builtin,
            Box::new(move || {
                let _ = handle.emit("google-changed", ());
            }),
        ))
    })))
}

/// Where `sync.db` is, for a process without the app: links follow the files it moves.
pub fn data_dir(dirs: &crate::state::AppDirs) -> PathBuf {
    #[cfg(debug_assertions)]
    let fake = fake_server().is_some();
    #[cfg(not(debug_assertions))]
    let fake = false;
    dirs.data.join(folder(fake))
}

fn open_browser(app: &AppHandle, url: &str) -> Result<(), String> {
    // Testing with a fake server: play the browser here instead of opening the real one.
    #[cfg(debug_assertions)]
    if fake_server().is_some() {
        let url = url.to_string();
        std::thread::spawn(move || {
            let _ = http::fake_browser().get(url).send();
        });
        return Ok(());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

/// Run `work` off the main thread.
async fn blocking<T: Send + 'static>(
    google: &State<'_, Managed>,
    work: impl FnOnce(&Google) -> Result<T, Error> + Send + 'static,
) -> Result<T, String> {
    let google = google.get()?;
    tauri::async_runtime::spawn_blocking(move || work(&google).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn google_status(app: AppHandle, google: State<'_, Managed>) -> Result<GoogleStatus, String> {
    if let Err(e) = google.get() {
        return Ok(GoogleStatus { error: Some(e), ..Default::default() });
    }
    blocking(&google, move |g| {
        let mut status = g.status();
        if status.account.is_some() {
            let sync = app.state::<engine::Engine>().status(g, &app.state::<AppState>());
            (status.waiting, status.calendar_blocked) = (sync.waiting, sync.calendar_blocked);
        }
        Ok(status)
    })
    .await
}

#[tauri::command]
pub async fn google_connect(app: AppHandle, google: State<'_, Managed>, parts: GoogleParts) -> Result<(), String> {
    let handle = app.clone();
    blocking(&google, move |g| g.connect(parts, &|url| open_browser(&handle, url))).await?;
    app.state::<engine::Engine>().request();
    crate::reminders::wake();
    crate::desktop::signed_in_to_google(&app);
    Ok(())
}

#[tauri::command]
pub async fn google_cancel_connect(google: State<'_, Managed>) -> Result<(), String> {
    blocking(&google, |g| {
        g.cancel_connect();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn google_disconnect(google: State<'_, Managed>) -> Result<GoogleDisconnected, String> {
    blocking(&google, |g| g.disconnect()).await
}

#[tauri::command]
pub async fn google_save_client(google: State<'_, Managed>, client_id: String, client_secret: String) -> Result<(), String> {
    blocking(&google, move |g| g.save_client(&client_id, &client_secret)).await
}

#[tauri::command]
pub async fn google_remove_client(google: State<'_, Managed>) -> Result<(), String> {
    blocking(&google, |g| g.remove_client()).await
}
