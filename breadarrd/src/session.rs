//! In-memory web portal sessions.
//!
//! Deliberately not persisted: a daemon restart logging everyone out is an
//! acceptable (and arguably desirable) property for a household request
//! portal, and it avoids storing anything long-lived on disk. The cookie
//! carries an opaque random token; the store maps it to the Jellyfin
//! identity verified at login.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use breadarr_shared::dto::PortalUser;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalSession {
    pub username: String,
    pub jellyfin_user_id: Option<String>,
    pub is_admin: bool,
    pub expires_at: Instant,
}

impl PortalSession {
    pub fn user(&self) -> PortalUser {
        PortalUser {
            watch_url: None,
            username: self.username.clone(),
            is_admin: self.is_admin,
            jellyfin_user_id: self.jellyfin_user_id.clone(),
        }
    }
}

pub struct SessionStore {
    inner: Mutex<HashMap<String, PortalSession>>,
    ttl: Duration,
}

impl SessionStore {
    pub fn new(ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// Creates a session and returns the opaque token to put in the cookie.
    /// Expired entries are pruned on every create so a long-lived daemon
    /// doesn't accumulate dead sessions.
    pub fn create(
        &self,
        username: &str,
        jellyfin_user_id: Option<String>,
        is_admin: bool,
    ) -> String {
        let token = new_token();
        let now = Instant::now();
        let mut map = self.inner.lock().expect("session store poisoned");
        map.retain(|_, s| s.expires_at > now);
        map.insert(
            token.clone(),
            PortalSession {
                username: username.to_string(),
                jellyfin_user_id,
                is_admin,
                expires_at: now + self.ttl,
            },
        );
        token
    }

    /// Looks a token up, treating an expired entry as absent (and removing
    /// it so it can't be resurrected).
    pub fn get(&self, token: &str) -> Option<PortalSession> {
        let mut map = self.inner.lock().expect("session store poisoned");
        match map.get(token) {
            Some(session) if session.expires_at > Instant::now() => Some(session.clone()),
            Some(_) => {
                map.remove(token);
                None
            }
            None => None,
        }
    }

    pub fn remove(&self, token: &str) {
        self.inner
            .lock()
            .expect("session store poisoned")
            .remove(token);
    }
}

/// 256 bits from the OS CSPRNG, hex-encoded: long enough that guessing or
/// timing a token is not a realistic attack.
///
/// Reads `/dev/urandom` rather than using `fastrand`: fastrand is WyRand, a
/// non-cryptographic PRNG with a 64-bit state, so four outputs from it are
/// one predictable stream, not 256 independent bits. Anyone holding one
/// session token could otherwise try to recover the state and predict
/// another user's (possibly admin) token.
fn new_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .expect("cannot read /dev/urandom for a session token");
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Per-username exponential backoff for failed portal logins.
///
/// The fixed sleep in the login handler only slows one request; an attacker
/// can open many parallel connections. This adds real state: after
/// [`FREE_ATTEMPTS`] failures the username is blocked for a growing window,
/// shared across every connection, and a successful login clears it.
#[derive(Default)]
pub struct LoginThrottle {
    inner: Mutex<HashMap<String, AttemptState>>,
}

#[derive(Debug, Default, Clone)]
struct AttemptState {
    failures: u32,
    blocked_until: Option<Instant>,
}

const FREE_ATTEMPTS: u32 = 5;
const BASE_BLOCK: Duration = Duration::from_secs(30);
const MAX_BLOCK: Duration = Duration::from_secs(15 * 60);

impl LoginThrottle {
    pub fn new() -> Self {
        Self::default()
    }

    /// `Err(retry_after)` when this username is currently locked out.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        let map = self.inner.lock().expect("login throttle poisoned");
        match map.get(key).and_then(|s| s.blocked_until) {
            Some(until) if until > Instant::now() => Err(until - Instant::now()),
            _ => Ok(()),
        }
    }

    pub fn record_failure(&self, key: &str) {
        let now = Instant::now();
        let mut map = self.inner.lock().expect("login throttle poisoned");
        let entry = map.entry(key.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= FREE_ATTEMPTS {
            let exponent = (entry.failures - FREE_ATTEMPTS).min(5);
            let block = BASE_BLOCK.saturating_mul(1u32 << exponent).min(MAX_BLOCK);
            entry.blocked_until = Some(now + block);
        }
        // Bound memory against a spray of random usernames: once the map is
        // large, keep only entries that are still locked out.
        if map.len() > 1024 {
            map.retain(|_, s| s.blocked_until.is_some_and(|t| t > now));
        }
    }

    pub fn record_success(&self, key: &str) {
        self.inner
            .lock()
            .expect("login throttle poisoned")
            .remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_reads_a_session() {
        let store = SessionStore::new(Duration::from_secs(60));
        let token = store.create("maya", Some("jf-1".into()), false);
        let session = store.get(&token).expect("session should exist");
        assert_eq!(session.username, "maya");
        assert_eq!(session.jellyfin_user_id.as_deref(), Some("jf-1"));
        assert!(!session.is_admin);
        assert_eq!(session.user().username, "maya");
    }

    #[test]
    fn tokens_are_unique_and_long() {
        let store = SessionStore::new(Duration::from_secs(60));
        let a = store.create("a", None, false);
        let b = store.create("b", None, false);
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn expired_sessions_are_absent_and_removed() {
        let store = SessionStore::new(Duration::ZERO);
        let token = store.create("maya", None, false);
        assert!(store.get(&token).is_none());
    }

    #[test]
    fn remove_ends_a_session() {
        let store = SessionStore::new(Duration::from_secs(60));
        let token = store.create("maya", None, true);
        assert!(store.get(&token).is_some());
        store.remove(&token);
        assert!(store.get(&token).is_none());
    }

    #[test]
    fn login_throttle_blocks_after_repeated_failures_and_clears_on_success() {
        let throttle = LoginThrottle::new();
        for _ in 0..FREE_ATTEMPTS {
            assert!(throttle.check("maya").is_ok());
            throttle.record_failure("maya");
        }
        assert!(throttle.check("maya").is_err());
        // A different username is unaffected.
        assert!(throttle.check("alex").is_ok());
        throttle.record_success("maya");
        assert!(throttle.check("maya").is_ok());
    }

    #[test]
    fn tokens_come_from_the_os_csprng_in_hex() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
