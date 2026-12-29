//! In-app App Lock: PIN / password lock screen with PBKDF2-HMAC-SHA256 hashing,
//! constant-time verification, in-memory brute-force backoff, and atomic persistence
//! to `<app data>/applock.json`.
//!
//! Security notes:
//! - Plaintext PINs/passwords are never stored, logged, or included in error messages.
//! - Only `{ version, salt_hex, iterations, hash_hex, auto_lock_minutes }` is written to disk.
//! - Protects NoteDeck on screen; note files on disk remain plaintext for external editors & Git.

use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::fsutil;

const CONFIG_VERSION: u32 = 1;
const FILE_NAME: &str = "applock.json";
const DEFAULT_ITERATIONS: u32 = 100_000;
const MIN_PASSCODE_LEN: usize = 4;
const MAX_PASSCODE_LEN: usize = 256;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;
pub const MAX_AUTO_LOCK_MINUTES: u32 = 240;
pub const DEFAULT_AUTO_LOCK_MINUTES: u32 = 15;
const FREE_ATTEMPTS: u32 = 5;
const MAX_BACKOFF_SECS: u64 = 30;
const BLOCK_SIZE: usize = 64;

/// On-disk schema stored in `<app data>/applock.json`.
#[derive(Clone, Serialize, Deserialize)]
struct PersistedLock {
    version: u32,
    salt_hex: String,
    iterations: u32,
    hash_hex: String,
    auto_lock_minutes: u32,
}

/// Public lock status returned to the UI over IPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppLockStatus {
    pub enabled: bool,
    pub locked: bool,
    pub auto_lock_minutes: u32,
    pub retry_after_secs: u64,
}

struct Runtime {
    persisted: Option<PersistedLock>,
    locked: bool,
    failed_attempts: u32,
    locked_until: Option<Instant>,
}

struct Inner {
    path: PathBuf,
    runtime: Mutex<Runtime>,
}

/// Managed application lock state (cheaply cloneable for `spawn_blocking`).
#[derive(Clone)]
pub struct AppLockState {
    inner: Arc<Inner>,
}

impl AppLockState {
    /// Load persisted lock configuration from `<data_dir>/applock.json`.
    /// When App Lock is enabled on disk, the app starts **locked**.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let persisted = match fsutil::read_opt(&path) {
            Ok(Some(bytes)) => match parse_persisted(&bytes) {
                Ok(cfg) => Some(cfg),
                Err(reason) => {
                    eprintln!("applock: ignoring invalid {}: {reason}", path.display());
                    None
                }
            },
            Ok(None) => None,
            Err(err) => {
                eprintln!("applock: cannot read {}: {err}", path.display());
                None
            }
        };
        let locked = persisted.is_some();
        Self {
            inner: Arc::new(Inner {
                path,
                runtime: Mutex::new(Runtime {
                    persisted,
                    locked,
                    failed_attempts: 0,
                    locked_until: None,
                }),
            }),
        }
    }

    fn lock_rt(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.inner.runtime.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn parse_persisted(bytes: &[u8]) -> Result<PersistedLock, String> {
    let mut cfg: PersistedLock =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid JSON: {e}"))?;
    if cfg.version != CONFIG_VERSION {
        return Err(format!("unsupported version {}", cfg.version));
    }
    if cfg.iterations == 0 {
        return Err("iterations must be greater than zero".into());
    }
    let salt = hex_decode(&cfg.salt_hex).ok_or("invalid salt_hex")?;
    if salt.len() < SALT_LEN {
        return Err("salt too short".into());
    }
    let hash = hex_decode(&cfg.hash_hex).ok_or("invalid hash_hex")?;
    if hash.len() != HASH_LEN {
        return Err("hash_hex must decode to 32 bytes".into());
    }
    cfg.auto_lock_minutes = clamp_timeout(cfg.auto_lock_minutes);
    Ok(cfg)
}

fn clamp_timeout(minutes: u32) -> u32 {
    minutes.min(MAX_AUTO_LOCK_MINUTES)
}

fn validate_new_passcode(code: &str) -> Result<(), String> {
    let chars = code.chars().count();
    if chars < MIN_PASSCODE_LEN {
        return Err(format!(
            "PIN or password must be at least {MIN_PASSCODE_LEN} characters long."
        ));
    }
    if code.len() > MAX_PASSCODE_LEN {
        return Err("PIN or password is too long.".into());
    }
    Ok(())
}

fn retry_after_secs(locked_until: Option<Instant>, now: Instant) -> u64 {
    match locked_until {
        Some(until) if until > now => {
            let rem = until.duration_since(now);
            rem.as_secs() + u64::from(rem.subsec_nanos() > 0)
        }
        _ => 0,
    }
}

/// Compute delay after `failed_attempts` consecutive failures.
/// First 4 failures have no delay; starting at the 5th failure, backs off 2s, 4s, 8s, 16s, 30s...
fn backoff_duration(failed_attempts: u32) -> Duration {
    if failed_attempts < FREE_ATTEMPTS {
        return Duration::ZERO;
    }
    let exp = (failed_attempts - FREE_ATTEMPTS).min(5);
    let secs = (2u64 << exp).min(MAX_BACKOFF_SECS);
    Duration::from_secs(secs)
}

fn status_from(rt: &Runtime, now: Instant) -> AppLockStatus {
    let enabled = rt.persisted.is_some();
    let auto_lock_minutes = rt
        .persisted
        .as_ref()
        .map(|p| clamp_timeout(p.auto_lock_minutes))
        .unwrap_or(0);
    AppLockStatus {
        enabled,
        locked: enabled && rt.locked,
        auto_lock_minutes,
        retry_after_secs: if enabled {
            retry_after_secs(rt.locked_until, now)
        } else {
            0
        },
    }
}

fn persist(path: &Path, cfg: &PersistedLock) -> Result<(), String> {
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fsutil::atomic_write(path, json.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn remove_persisted(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Could not remove lock configuration: {e}")),
    }
}

fn verify_passcode_with_backoff(
    state: &AppLockState,
    code: &str,
    now: Instant,
    unlock_on_success: bool,
) -> Result<AppLockStatus, String> {
    let snapshot = {
        let rt = state.lock_rt();
        let Some(ref cfg) = rt.persisted else {
            return Ok(status_from(&rt, now));
        };
        let wait = retry_after_secs(rt.locked_until, now);
        if wait > 0 {
            return Err(format!(
                "Too many failed attempts. Try again in {wait} second{}.",
                if wait == 1 { "" } else { "s" }
            ));
        }
        cfg.clone()
    };

    // Derive outside the mutex so concurrent status checks stay responsive.
    let salt = hex_decode(&snapshot.salt_hex).ok_or("Stored lock configuration is invalid.")?;
    let expected = hex_decode(&snapshot.hash_hex).ok_or("Stored lock configuration is invalid.")?;
    let mut derived = [0u8; HASH_LEN];
    pbkdf2_hmac_sha256(code.as_bytes(), &salt, snapshot.iterations, &mut derived);
    let ok = constant_time_eq(&derived, &expected);

    let mut rt = state.lock_rt();
    // Guard against concurrent config changes while PBKDF2 was running.
    if rt.persisted.as_ref().map(|p| (&p.salt_hex, &p.hash_hex))
        != Some((&snapshot.salt_hex, &snapshot.hash_hex))
    {
        return Err("App Lock settings changed. Please try again.".into());
    }

    if ok {
        rt.failed_attempts = 0;
        rt.locked_until = None;
        if unlock_on_success {
            rt.locked = false;
        }
        Ok(status_from(&rt, now))
    } else {
        rt.failed_attempts = rt.failed_attempts.saturating_add(1);
        let delay = backoff_duration(rt.failed_attempts);
        if !delay.is_zero() {
            rt.locked_until = Some(now + delay);
            let secs = delay.as_secs();
            Err(format!(
                "Incorrect PIN or password. Try again in {secs} second{}.",
                if secs == 1 { "" } else { "s" }
            ))
        } else {
            Err("Incorrect PIN or password.".into())
        }
    }
}

/// Return the current App Lock status.
pub fn status(state: &AppLockState) -> AppLockStatus {
    status_at(state, Instant::now())
}

fn status_at(state: &AppLockState, now: Instant) -> AppLockStatus {
    let rt = state.lock_rt();
    status_from(&rt, now)
}

/// Enable App Lock or change the existing PIN/password.
/// If App Lock is already enabled, `current` is required and verified (with backoff).
pub fn set_passcode(
    state: &AppLockState,
    current: Option<String>,
    new_code: String,
    auto_lock_minutes: Option<u32>,
) -> Result<AppLockStatus, String> {
    set_passcode_at(state, current, new_code, auto_lock_minutes, DEFAULT_ITERATIONS, Instant::now())
}

fn set_passcode_at(
    state: &AppLockState,
    current: Option<String>,
    new_code: String,
    auto_lock_minutes: Option<u32>,
    iterations: u32,
    now: Instant,
) -> Result<AppLockStatus, String> {
    validate_new_passcode(&new_code)?;

    let (already_enabled, existing_timeout) = {
        let rt = state.lock_rt();
        (
            rt.persisted.is_some(),
            rt.persisted.as_ref().map(|p| clamp_timeout(p.auto_lock_minutes)),
        )
    };

    if already_enabled {
        let current = current
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Current PIN or password is required.".to_string())?;
        verify_passcode_with_backoff(state, &current, now, false)?;
    }

    let salt = random_salt();
    let mut hash = [0u8; HASH_LEN];
    pbkdf2_hmac_sha256(new_code.as_bytes(), &salt, iterations, &mut hash);

    let cfg = PersistedLock {
        version: CONFIG_VERSION,
        salt_hex: hex_encode(&salt),
        iterations,
        hash_hex: hex_encode(&hash),
        auto_lock_minutes: auto_lock_minutes
            .map(clamp_timeout)
            .or(existing_timeout)
            .unwrap_or(DEFAULT_AUTO_LOCK_MINUTES),
    };

    persist(&state.inner.path, &cfg)?;

    let mut rt = state.lock_rt();
    rt.persisted = Some(cfg);
    rt.locked = false;
    rt.failed_attempts = 0;
    rt.locked_until = None;
    Ok(status_from(&rt, now))
}

/// Unlock the app with the stored PIN/password (enforces brute-force backoff).
pub fn unlock(state: &AppLockState, code: String) -> Result<AppLockStatus, String> {
    unlock_at(state, code, Instant::now())
}

fn unlock_at(state: &AppLockState, code: String, now: Instant) -> Result<AppLockStatus, String> {
    verify_passcode_with_backoff(state, &code, now, true)
}

/// Lock the app immediately (no-op when App Lock is disabled).
pub fn lock(state: &AppLockState) -> AppLockStatus {
    lock_at(state, Instant::now())
}

fn lock_at(state: &AppLockState, now: Instant) -> AppLockStatus {
    let mut rt = state.lock_rt();
    if rt.persisted.is_some() {
        rt.locked = true;
    }
    status_from(&rt, now)
}

/// Disable App Lock and delete `<app data>/applock.json` after verifying `current`.
pub fn disable(state: &AppLockState, current: String) -> Result<AppLockStatus, String> {
    disable_at(state, current, Instant::now())
}

fn disable_at(state: &AppLockState, current: String, now: Instant) -> Result<AppLockStatus, String> {
    let enabled = state.lock_rt().persisted.is_some();
    if !enabled {
        return Ok(status_at(state, now));
    }
    if current.is_empty() {
        return Err("Current PIN or password is required.".into());
    }
    verify_passcode_with_backoff(state, &current, now, false)?;
    remove_persisted(&state.inner.path)?;

    let mut rt = state.lock_rt();
    rt.persisted = None;
    rt.locked = false;
    rt.failed_attempts = 0;
    rt.locked_until = None;
    Ok(status_from(&rt, now))
}

/// Update the idle auto-lock timeout (clamped to `0..=240`, where `0` = manual only).
pub fn set_timeout(state: &AppLockState, minutes: u32) -> Result<AppLockStatus, String> {
    let clamped = clamp_timeout(minutes);
    let updated = {
        let rt = state.lock_rt();
        if rt.persisted.is_none() {
            return Err("App Lock is not enabled.".into());
        }
        if rt.locked {
            return Err("Unlock NoteDeck before changing App Lock settings.".into());
        }
        let mut cfg = rt.persisted.clone().unwrap();
        cfg.auto_lock_minutes = clamped;
        cfg
    };

    persist(&state.inner.path, &updated)?;

    let mut rt = state.lock_rt();
    if let Some(ref mut cfg) = rt.persisted {
        cfg.auto_lock_minutes = clamped;
    }
    Ok(status_from(&rt, Instant::now()))
}

// ------------------------------------------------------------ crypto helpers

fn random_salt() -> [u8; SALT_LEN] {
    *Uuid::new_v4().as_bytes()
}

/// Constant-time equality comparison for fixed/derived byte slices.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    black_box(diff) == 0
}

fn hmac_precompute(key: &[u8]) -> (Sha256, Sha256) {
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = Sha256::digest(key);
        key_block[..HASH_LEN].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    let mut outer = Sha256::new();
    outer.update(opad);
    (inner, outer)
}

#[inline]
fn hmac_with_state(inner_base: &Sha256, outer_base: &Sha256, msg: &[u8]) -> [u8; HASH_LEN] {
    let mut inner = inner_base.clone();
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = outer_base.clone();
    outer.update(inner_digest);
    let out = outer.finalize();

    let mut res = [0u8; HASH_LEN];
    res.copy_from_slice(&out);
    res
}

/// Pure-Rust PBKDF2-HMAC-SHA256 (RFC 2898 §5.2).
/// Precomputes HMAC inner/outer key states once for speed across high iteration counts.
pub fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    assert!(iterations >= 1, "PBKDF2 iterations must be >= 1");
    let (inner_base, outer_base) = hmac_precompute(password);

    let mut block_idx: u32 = 1;
    let mut offset = 0usize;
    while offset < out.len() {
        let mut inner = inner_base.clone();
        inner.update(salt);
        inner.update(block_idx.to_be_bytes());
        let inner_digest = inner.finalize();

        let mut outer = outer_base.clone();
        outer.update(inner_digest);
        let first = outer.finalize();

        let mut u = [0u8; HASH_LEN];
        u.copy_from_slice(&first);
        let mut t = u;

        for _ in 1..iterations {
            u = hmac_with_state(&inner_base, &outer_base, &u);
            for (ti, ui) in t.iter_mut().zip(u.iter()) {
                *ti ^= *ui;
            }
        }

        let take = (out.len() - offset).min(HASH_LEN);
        out[offset..offset + take].copy_from_slice(&t[..take]);
        offset += take;
        block_idx = block_idx.wrapping_add(1);
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(tag: &str) -> PathBuf {
        fsutil::tests::temp_dir(&format!("applock-{tag}"))
    }

    #[test]
    fn pbkdf2_hmac_sha256_matches_known_vectors() {
        // RFC 7914 / standard PBKDF2-HMAC-SHA256 test vectors.
        let mut out = [0u8; 32];

        pbkdf2_hmac_sha256(b"password", b"salt", 1, &mut out);
        assert_eq!(
            hex_encode(&out),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );

        pbkdf2_hmac_sha256(b"password", b"salt", 2, &mut out);
        assert_eq!(
            hex_encode(&out),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );

        pbkdf2_hmac_sha256(b"password", b"salt", 4096, &mut out);
        assert_eq!(
            hex_encode(&out),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn pbkdf2_hmac_sha256_long_key_and_multi_block() {
        // Key longer than SHA-256 block size (64 bytes) and dkLen > 32 bytes.
        let pw = b"passwordPASSWORDpassword";
        let salt = b"saltSALTsaltSALTsaltSALTsaltSALTsalt";
        let mut out = [0u8; 40];
        pbkdf2_hmac_sha256(pw, salt, 4096, &mut out);
        assert_eq!(
            hex_encode(&out),
            "348c89dbcbd32b2f32d814b8116e84cf2b17347ebc1800181c4e2a1fb8dd53e1c635518c7dac47e9"
        );

        let long_pw = [b'k'; 100];
        let mut out_long = [0u8; 32];
        pbkdf2_hmac_sha256(&long_pw, b"salt", 2, &mut out_long);
        assert_eq!(hex_encode(&out_long), "2c1357648009149f57e4d5544c3435bbca87a6b231300fa3abb2a89b50f56ec3");
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn hex_roundtrip_and_invalid_input() {
        let raw = [0x00u8, 0x0f, 0xa5, 0xff];
        let encoded = hex_encode(&raw);
        assert_eq!(encoded, "000fa5ff");
        assert_eq!(hex_decode(&encoded), Some(raw.to_vec()));
        assert_eq!(hex_decode("000FA5FF"), Some(raw.to_vec()));
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn lifecycle_set_lock_unlock_change_disable_and_persistence() {
        let dir = test_dir("lifecycle");
        let state = AppLockState::load(&dir);

        // Initially disabled and unlocked.
        let s = status(&state);
        assert!(!s.enabled && !s.locked && s.auto_lock_minutes == 0);

        // Locking when disabled is a no-op.
        assert!(!lock(&state).locked);

        // Rejects short passcodes.
        assert!(set_passcode_at(&state, None, "123".into(), None, 1000, Instant::now()).is_err());

        // Enable with passcode (fast iteration count for unit test).
        let secret = "my-super-secret-pin-4829";
        let s = set_passcode_at(&state, None, secret.into(), Some(10), 1000, Instant::now()).unwrap();
        assert!(s.enabled);
        assert!(!s.locked); // stays unlocked during setup
        assert_eq!(s.auto_lock_minutes, 10);

        // Persisted file exists and contains NO plaintext secret.
        let file = dir.join(FILE_NAME);
        let raw = fs::read_to_string(&file).unwrap();
        assert!(!raw.contains(secret));
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["iterations"], 1000);
        assert_eq!(json["auto_lock_minutes"], 10);
        assert!(json["salt_hex"].as_str().unwrap().len() == SALT_LEN * 2);
        assert!(json["hash_hex"].as_str().unwrap().len() == HASH_LEN * 2);

        // Reloading from disk starts LOCKED.
        let reloaded = AppLockState::load(&dir);
        let rs = status(&reloaded);
        assert!(rs.enabled && rs.locked && rs.auto_lock_minutes == 10);

        // Cannot change timeout while locked.
        assert!(set_timeout(&reloaded, 30).is_err());

        // Wrong passcode fails and stays locked.
        assert!(unlock_at(&reloaded, "wrong-pin".into(), Instant::now()).is_err());
        assert!(status(&reloaded).locked);

        // Correct passcode unlocks.
        let us = unlock_at(&reloaded, secret.into(), Instant::now()).unwrap();
        assert!(us.enabled && !us.locked && us.retry_after_secs == 0);

        // Manual lock locks again.
        assert!(lock(&reloaded).locked);
        assert!(unlock_at(&reloaded, secret.into(), Instant::now()).is_ok());

        // Changing passcode requires current.
        assert!(set_passcode_at(&reloaded, None, "new-pin-99".into(), None, 1000, Instant::now()).is_err());
        assert!(set_passcode_at(&reloaded, Some("wrong".into()), "new-pin-99".into(), None, 1000, Instant::now()).is_err());

        let new_secret = "new-pin-99";
        let cs = set_passcode_at(&reloaded, Some(secret.into()), new_secret.into(), None, 1000, Instant::now()).unwrap();
        assert!(cs.enabled && !cs.locked && cs.auto_lock_minutes == 10);

        // Old passcode no longer works; new passcode works.
        assert!(lock(&reloaded).locked);
        assert!(unlock_at(&reloaded, secret.into(), Instant::now()).is_err());
        assert!(unlock_at(&reloaded, new_secret.into(), Instant::now()).is_ok());

        // Disabling requires current passcode.
        assert!(disable_at(&reloaded, "wrong".into(), Instant::now()).is_err());
        assert!(file.exists());
        let ds = disable_at(&reloaded, new_secret.into(), Instant::now()).unwrap();
        assert!(!ds.enabled && !ds.locked);
        assert!(!file.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn brute_force_backoff_escalates_and_resets_on_success() {
        let dir = test_dir("backoff");
        let state = AppLockState::load(&dir);
        let t0 = Instant::now();

        set_passcode_at(&state, None, "correct-1234".into(), Some(5), 500, t0).unwrap();
        lock_at(&state, t0);

        // First 4 failures: no delay.
        for i in 1..=4 {
            let err = unlock_at(&state, "nope".into(), t0).unwrap_err();
            assert!(!err.contains("Try again"), "attempt {i} should not back off: {err}");
            assert_eq!(status_at(&state, t0).retry_after_secs, 0);
        }

        // 5th failure triggers 2s backoff.
        let err5 = unlock_at(&state, "nope".into(), t0).unwrap_err();
        assert!(err5.contains("2 seconds"), "unexpected: {err5}");
        assert_eq!(status_at(&state, t0).retry_after_secs, 2);

        // Even the correct passcode is blocked during backoff.
        let blocked = unlock_at(&state, "correct-1234".into(), t0 + Duration::from_secs(1)).unwrap_err();
        assert!(blocked.contains("Too many failed attempts"), "unexpected: {blocked}");

        // After backoff expires, another failure triggers 4s backoff.
        let t6 = t0 + Duration::from_secs(3);
        let err6 = unlock_at(&state, "nope".into(), t6).unwrap_err();
        assert!(err6.contains("4 seconds"), "unexpected: {err6}");

        // Backoff caps at MAX_BACKOFF_SECS (30s).
        assert_eq!(backoff_duration(5), Duration::from_secs(2));
        assert_eq!(backoff_duration(6), Duration::from_secs(4));
        assert_eq!(backoff_duration(7), Duration::from_secs(8));
        assert_eq!(backoff_duration(8), Duration::from_secs(16));
        assert_eq!(backoff_duration(9), Duration::from_secs(30));
        assert_eq!(backoff_duration(50), Duration::from_secs(30));

        // Succeeding after wait resets failure counter.
        let t_ok = t6 + Duration::from_secs(5);
        assert!(unlock_at(&state, "correct-1234".into(), t_ok).is_ok());
        assert_eq!(status_at(&state, t_ok).retry_after_secs, 0);
        lock_at(&state, t_ok);
        let err_after = unlock_at(&state, "nope".into(), t_ok).unwrap_err();
        assert!(!err_after.contains("Try again"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_is_clamped_and_persisted() {
        let dir = test_dir("timeout");
        let state = AppLockState::load(&dir);

        assert!(set_timeout(&state, 15).is_err()); // disabled

        let s = set_passcode_at(&state, None, "abcd".into(), Some(999), 500, Instant::now()).unwrap();
        assert_eq!(s.auto_lock_minutes, MAX_AUTO_LOCK_MINUTES);

        let s2 = set_timeout(&state, 0).unwrap();
        assert_eq!(s2.auto_lock_minutes, 0);

        let s3 = set_timeout(&state, 500).unwrap();
        assert_eq!(s3.auto_lock_minutes, MAX_AUTO_LOCK_MINUTES);

        let reloaded = AppLockState::load(&dir);
        assert_eq!(status(&reloaded).auto_lock_minutes, MAX_AUTO_LOCK_MINUTES);

        let _ = fs::remove_dir_all(&dir);
    }
}
