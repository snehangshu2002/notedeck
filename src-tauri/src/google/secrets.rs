//! Where the refresh token and the user's own client secret are kept: the system keyring, or
//! memory when there is none (then the sign-in lasts until NoteDeck closes).

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use keyring_core::{CredentialStore, Entry, Error};

const SERVICE: &str = "dev.notedeck.app.google";

/// A token, code or client secret. It never shows in `Debug` output.
#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Secret(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// The keyring is missing, locked or refused. Carries no detail: nothing can be done with it.
#[derive(Debug, PartialEq, Eq)]
pub struct Unavailable;

pub trait TokenStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable>;
    fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable>;
    /// Deleting what isn't there succeeds.
    fn delete(&self, key: &str) -> Result<(), Unavailable>;
}

#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, Secret>>);

impl MemoryStore {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Secret>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl TokenStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
        Ok(self.map().get(key).cloned())
    }

    fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable> {
        self.map().insert(key.into(), value.clone());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), Unavailable> {
        self.map().remove(key);
        Ok(())
    }
}

type Connect = Box<dyn Fn() -> keyring_core::Result<Arc<CredentialStore>> + Send + Sync>;

/// The system keyring. It is connected on first use, never at start.
pub struct KeyringStore {
    connect: Connect,
    store: Mutex<Option<Arc<CredentialStore>>>,
}

fn system_store() -> keyring_core::Result<Arc<CredentialStore>> {
    #[cfg(target_os = "linux")]
    let store: Arc<CredentialStore> = zbus_secret_service_keyring_store::Store::new()?;
    #[cfg(windows)]
    let store: Arc<CredentialStore> = windows_native_keyring_store::Store::new()?;
    // The login keychain: the other kind needs an app signed with an entitlement.
    #[cfg(target_os = "macos")]
    let store: Arc<CredentialStore> = apple_native_keyring_store::keychain::Store::new()?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    return Ok(store);
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err(Error::NoDefaultStore)
}

impl KeyringStore {
    pub fn system() -> Self {
        Self::with(Box::new(system_store))
    }

    fn with(connect: Connect) -> Self {
        KeyringStore { connect, store: Mutex::new(None) }
    }

    fn entry(&self, key: &str) -> Result<Entry, Unavailable> {
        let store = {
            let mut slot = self.store.lock().unwrap_or_else(|e| e.into_inner());
            match &*slot {
                Some(s) => s.clone(),
                // A failure is not remembered: the keyring may be there next time.
                None => slot.insert((self.connect)().map_err(|_| Unavailable)?).clone(),
            }
        };
        #[cfg(all(windows, not(test)))]
        let entry = Entry::new_in_store_with_modifiers(&store, SERVICE, key, &modifiers());
        #[cfg(any(not(windows), test))]
        let entry = Entry::new_in_store(&store, SERVICE, key);
        entry.map_err(|_| Unavailable)
    }
}

impl TokenStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
        match self.entry(key)?.get_password() {
            Ok(p) => Ok(Some(Secret::new(p))),
            Err(Error::NoEntry) => Ok(None),
            // The error can carry the stored bytes, so it is dropped, not passed on.
            Err(_) => Err(Unavailable),
        }
    }

    fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable> {
        self.entry(key)?.set_password(value.expose()).map_err(|_| Unavailable)
    }

    fn delete(&self, key: &str) -> Result<(), Unavailable> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(_) => Err(Unavailable),
        }
    }
}

/// How long a keyring call may take, unlock prompt included.
/// What an entry is made with on Windows: kept on this computer. The crate's default,
/// Enterprise, lets the sign-in roam to the other computers of a domain account.
#[cfg(any(windows, test))]
fn modifiers() -> std::collections::HashMap<&'static str, &'static str> {
    std::collections::HashMap::from([("persistence", "Local")])
}

pub const KEYRING_LIMIT: Duration = Duration::from_secs(60);

type Job = Box<dyn FnOnce() + Send>;

/// Gives up waiting for a store after a time limit, so that an ignored unlock prompt can't
/// block the app for good. All calls run in order on one thread of their own: one that was
/// given up on still happens, but never after a later one (a late write can't undo a delete).
pub struct Timed {
    inner: Arc<dyn TokenStore>,
    limit: Duration,
    /// The thread's queue and the number of the last job put in it.
    queue: Mutex<(Option<mpsc::Sender<Job>>, u64)>,
    finished: Arc<AtomicU64>,
    /// The newest job that was given up on.
    overdue: AtomicU64,
}

impl Timed {
    pub fn new(inner: Arc<dyn TokenStore>, limit: Duration) -> Self {
        Timed { inner, limit, queue: Mutex::new((None, 0)), finished: Arc::default(), overdue: AtomicU64::new(0) }
    }

    /// `changes`: whether the call still matters after nobody waits for it.
    fn call<T: Send + 'static>(
        &self,
        changes: bool,
        work: impl FnOnce(&dyn TokenStore) -> Result<T, Unavailable> + Send + 'static,
    ) -> Result<T, Unavailable> {
        // While the thread hangs on an older call, don't wait a second time.
        let stuck = self.overdue.load(Ordering::SeqCst) > self.finished.load(Ordering::SeqCst);
        if stuck && !changes {
            return Err(Unavailable);
        }
        let (tx, rx) = mpsc::channel();
        let number = {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.1 += 1;
            let number = queue.1;
            let (inner, finished) = (self.inner.clone(), self.finished.clone());
            let job: Job = Box::new(move || {
                let result = work(&*inner);
                finished.store(number, Ordering::SeqCst);
                let _ = tx.send(result);
            });
            let sender = queue.0.get_or_insert_with(|| {
                let (sender, jobs) = mpsc::channel::<Job>();
                std::thread::spawn(move || jobs.into_iter().for_each(|job| job()));
                sender
            });
            sender.send(job).map_err(|_| Unavailable)?;
            number
        };
        if stuck {
            return Err(Unavailable);
        }
        rx.recv_timeout(self.limit).unwrap_or_else(|_| {
            self.overdue.fetch_max(number, Ordering::SeqCst);
            Err(Unavailable)
        })
    }
}

impl TokenStore for Timed {
    fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
        let key = key.to_string();
        self.call(false, move |s| s.get(&key))
    }

    fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable> {
        let (key, value) = (key.to_string(), value.clone());
        self.call(true, move |s| s.set(&key, &value))
    }

    fn delete(&self, key: &str) -> Result<(), Unavailable> {
        let key = key.to_string();
        self.call(true, move |s| s.delete(&key))
    }
}

/// The keeping place plus memory for what it would not take.
pub struct Secrets {
    keeper: Box<dyn TokenStore>,
    session: MemoryStore,
}

impl Secrets {
    pub fn new(keeper: Box<dyn TokenStore>) -> Self {
        Secrets { keeper, session: MemoryStore::default() }
    }

    /// Keep `value`. `false`: only until NoteDeck closes.
    pub fn put(&self, key: &str, value: &Secret) -> bool {
        match self.keeper.set(key, value) {
            Ok(()) => {
                let _ = self.session.delete(key);
                true
            }
            Err(Unavailable) => {
                // An older value must not be left behind in the keyring.
                let _ = self.keeper.delete(key);
                let _ = self.session.set(key, value);
                false
            }
        }
    }

    /// Keep `value` in memory only, taking it out of the keyring.
    pub fn hold_for_session(&self, key: &str, value: &Secret) {
        let _ = self.keeper.delete(key);
        let _ = self.session.set(key, value);
    }

    pub fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
        match self.session.get(key)? {
            Some(s) => Ok(Some(s)),
            None => self.keeper.get(key),
        }
    }

    /// Held for this session only. Never touches the keyring.
    pub fn in_session(&self, key: &str) -> bool {
        matches!(self.session.get(key), Ok(Some(_)))
    }

    /// Forget `key`. `Err`: it may still be in the keyring.
    pub fn remove(&self, key: &str) -> Result<(), Unavailable> {
        let _ = self.session.delete(key);
        self.keeper.delete(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 19
    #[test]
    fn windows_entries_stay_on_this_computer() {
        assert_eq!(modifiers().get("persistence"), Some(&"Local"));
    }

    #[test]
    fn keyring_store_keeps_reads_and_forgets() {
        let store = KeyringStore::with(Box::new(|| Ok(keyring_core::mock::Store::new()? as Arc<CredentialStore>)));
        assert_eq!(store.get("k"), Ok(None));
        store.set("k", &Secret::new("v")).unwrap();
        assert_eq!(store.get("k"), Ok(Some(Secret::new("v"))));
        store.delete("k").unwrap();
        store.delete("k").unwrap();
        assert_eq!(store.get("k"), Ok(None));
    }

    #[test]
    fn no_keyring_keeps_the_secret_for_the_session_only() {
        let secrets = Secrets::new(Box::new(KeyringStore::with(Box::new(|| Err(Error::NoDefaultStore)))));
        assert!(!secrets.put("k", &Secret::new("v")));
        assert!(secrets.in_session("k"));
        assert_eq!(secrets.get("k"), Ok(Some(Secret::new("v"))));
        assert_eq!(secrets.remove("k"), Err(Unavailable));
        assert!(!secrets.in_session("k"));
        assert_eq!(secrets.get("k"), Err(Unavailable));
    }

    /// A store whose every call waits until the test lets it through.
    struct Gated(Mutex<mpsc::Receiver<()>>, Arc<MemoryStore>);

    impl Gated {
        fn wait(&self) -> &MemoryStore {
            let _ = self.0.lock().unwrap().recv();
            &self.1
        }
    }

    impl TokenStore for Gated {
        fn get(&self, key: &str) -> Result<Option<Secret>, Unavailable> {
            self.wait().get(key)
        }
        fn set(&self, key: &str, value: &Secret) -> Result<(), Unavailable> {
            self.wait().set(key, value)
        }
        fn delete(&self, key: &str) -> Result<(), Unavailable> {
            self.wait().delete(key)
        }
    }

    #[test]
    fn a_keyring_that_does_not_answer_is_given_up_on_and_calls_stay_in_order() {
        let (release, gate) = mpsc::channel();
        let memory = Arc::new(MemoryStore::default());
        let timed = Timed::new(Arc::new(Gated(Mutex::new(gate), memory.clone())), Duration::from_millis(100));
        assert_eq!(timed.set("k", &Secret::new("v")), Err(Unavailable));
        // Nobody waits again while the first call hangs.
        let start = std::time::Instant::now();
        assert_eq!(timed.get("k"), Err(Unavailable));
        assert_eq!(timed.delete("k"), Err(Unavailable));
        assert!(start.elapsed() < Duration::from_millis(90));
        // The write and then the delete happen once the keyring answers.
        release.send(()).unwrap();
        release.send(()).unwrap();
        drop(release);
        let mut answer = timed.get("k");
        for _ in 0..100 {
            if answer.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            answer = timed.get("k");
        }
        assert_eq!(answer, Ok(None));
        assert_eq!(memory.get("k"), Ok(None));
    }

    #[test]
    fn debug_text_is_redacted() {
        assert_eq!(format!("{:?}", Some(Secret::new("hunter2"))), "Some(Secret(…))");
    }
}
