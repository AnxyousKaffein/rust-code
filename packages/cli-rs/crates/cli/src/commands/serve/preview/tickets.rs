//! Single-use connect tickets (TS `PtyTicket`): a ticket authorizes one
//! upgrade to one target (a PTY id or a client MCP name) in one directory,
//! expires after 60s, and is consumed atomically on first matching use.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long an unconsumed ticket stays valid (TS `DEFAULT_TTL`).
const TTL: Duration = Duration::from_secs(60);
/// Cache capacity (TS `CAPACITY`).
const CAPACITY: usize = 10_000;

struct Stored {
    /// `pty:<id>` or `mcp:<client name>`.
    target: String,
    directory: Option<String>,
    expires: Instant,
}

fn tickets() -> &'static Arc<Mutex<HashMap<String, Stored>>> {
    static TICKETS: OnceLock<Arc<Mutex<HashMap<String, Stored>>>> = OnceLock::new();
    TICKETS.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

/// Mints a ticket for `target` in `directory` (TS `issue`): random UUID,
/// stored with its scope; returns `(ticket, expires_in_seconds)`.
pub(super) fn issue(target: &str, directory: Option<&str>) -> (String, i64) {
    // TS mints a random UUID; the preview reuses its ascending-id generator
    // (unguessable enough for a 60s single-use local ticket).
    let ticket = format!("pty_{}", opencode_api::id::ascending());
    let mut guard = tickets().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() >= CAPACITY {
        // Evict expired first, then the oldest arbitrary entry.
        let now = Instant::now();
        guard.retain(|_, stored| stored.expires > now);
        if guard.len() >= CAPACITY
            && let Some(key) = guard.keys().next().cloned()
        {
            guard.remove(&key);
        }
    }
    guard.insert(
        ticket.clone(),
        Stored {
            target: target.to_owned(),
            directory: directory.map(ToOwned::to_owned),
            expires: Instant::now() + TTL,
        },
    );
    (ticket, TTL.as_secs() as i64)
}

/// Consumes `ticket` iff its stored scope matches `(target, directory)`
/// (TS `consume` via `invalidateWhen`): a match removes it; a mismatch or an
/// expired ticket fails (mismatch keeps the ticket, like TS).
pub(super) fn consume(ticket: &str, target: &str, directory: Option<&str>) -> bool {
    let mut guard = tickets().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(stored) = guard.get(ticket) else { return false };
    if stored.expires <= Instant::now() {
        guard.remove(ticket);
        return false;
    }
    if stored.target == target && stored.directory.as_deref() == directory {
        guard.remove(ticket);
        true
    } else {
        false
    }
}
