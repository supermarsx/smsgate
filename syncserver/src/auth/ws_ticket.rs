//! Single-use browser WebSocket admission tickets. No long-lived bearer in the URL.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use super::session::generate_token;

const TTL: Duration = Duration::from_secs(20);
const MAX_PENDING: usize = 1024;
const MAX_PENDING_PER_SESSION: usize = 4;

struct Ticket {
    session: String,
    expires_at: Instant,
}

#[derive(Default)]
pub(crate) struct WsTicketStore {
    pending: Mutex<HashMap<[u8; 32], Ticket>>,
}

fn digest(ticket: &str) -> [u8; 32] {
    Sha256::digest(ticket.as_bytes()).into()
}

impl WsTicketStore {
    pub fn issue(&self, session: &str) -> Option<String> {
        let now = Instant::now();
        let mut pending = self.pending.lock().ok()?;
        pending.retain(|_, entry| entry.expires_at > now);
        if pending.len() >= MAX_PENDING
            || pending
                .values()
                .filter(|entry| entry.session == session)
                .count()
                >= MAX_PENDING_PER_SESSION
        {
            return None;
        }
        let ticket = generate_token();
        pending.insert(
            digest(&ticket),
            Ticket {
                session: session.to_owned(),
                expires_at: now + TTL,
            },
        );
        Some(ticket)
    }

    pub fn consume(&self, ticket: &str) -> Option<String> {
        if ticket.len() != 64 || !ticket.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let entry = self.pending.lock().ok()?.remove(&digest(ticket))?;
        (entry.expires_at > Instant::now()).then_some(entry.session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_is_single_use_and_expiration_is_enforced() {
        let store = WsTicketStore::default();
        let first = store.issue("fixture-session").unwrap();
        assert_eq!(store.consume(&first).as_deref(), Some("fixture-session"));
        assert!(store.consume(&first).is_none());
        let next = store.issue("fixture-session").unwrap();
        store
            .pending
            .lock()
            .unwrap()
            .get_mut(&digest(&next))
            .unwrap()
            .expires_at = Instant::now();
        assert!(store.consume(&next).is_none());
    }

    #[test]
    fn one_session_cannot_fill_the_pending_store() {
        let store = WsTicketStore::default();
        for _ in 0..MAX_PENDING_PER_SESSION {
            assert!(store.issue("fixture-session").is_some());
        }
        assert!(store.issue("fixture-session").is_none());
        assert!(store.issue("different-fixture").is_some());
    }
}
