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

/// 256 bits from fastrand's OS-entropy-seeded generator, hex-encoded: long
/// enough that guessing or timing a token is not a realistic attack.
fn new_token() -> String {
    format!(
        "{:016x}{:016x}{:016x}{:016x}",
        fastrand::u64(..),
        fastrand::u64(..),
        fastrand::u64(..),
        fastrand::u64(..)
    )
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
}
