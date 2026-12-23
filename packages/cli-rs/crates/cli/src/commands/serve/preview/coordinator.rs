//! Process-local session run coordinator.
//!
//! Rust port of `SessionRunCoordinator` (`packages/core/src/session/run-coordinator.ts`): one
//! execution (a busy period) per session, started by the first wake, draining until the doorbell
//! stays quiet. Different sessions run concurrently; the same session never overlaps itself.
//! `session.active` reads this same map, so a session is reported running exactly while this
//! process owns its execution — never from durable claims or inbox rows.
//!
//! Interruption is cooperative: `interrupt` flips the generation's stop flag and the drain loop
//! wakes to settle. The drain task is never aborted, so its settlement (removing the entry and
//! releasing `await_idle` waiters) always runs. A `watch` channel per generation carries the
//! stopped flag — a late wake on a stopped generation is dropped, never revived.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tokio::sync::Mutex;
use tokio::sync::watch;

/// How much fresh work a wake may promote: `input` promotes everything pending, `steer` only
/// steered and control items. Mirrors `SessionInbox.Promotable` in TypeScript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Promotable {
    Steer,
    Input,
}

impl Promotable {
    fn wider(self, other: Self) -> Self {
        if self == Self::Input || other == Self::Input { Self::Input } else { Self::Steer }
    }
}

type DrainFn = dyn Fn(String, bool, Promotable, watch::Receiver<bool>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
    + Send
    + Sync;

struct Execution {
    generation: u64,
    /// Flips to `true` on interrupt; the drain loop observes it and settles without redraining.
    stopped: watch::Sender<bool>,
    pending_wake: Option<Promotable>,
    /// A `Continue` wake (skill activation) forces a step even with no promotable inbox item.
    force_next: bool,
}

struct Inner {
    executions: HashMap<String, Execution>,
    next_generation: u64,
}

#[derive(Clone)]
pub(super) struct Coordinator {
    inner: Arc<Mutex<Inner>>,
    drain: Arc<DrainFn>,
    bus: Option<super::event_bus::EventBus>,
    /// Runtime that owns drains. Captured where the coordinator is built
    /// (the server runtime); wakes arriving from short-lived runtimes
    /// (plugin commands on blocking threads) must still spawn there, or
    /// the drain dies with the caller's runtime.
    handle: Option<tokio::runtime::Handle>,
}

impl Coordinator {
    /// `drain(session_id, force, promotable)` runs the runner for one busy period. It returns
    /// once the session would go idle; the coordinator re-drains while wakes keep coming.
    pub(super) fn new<F, Fut>(drain: F) -> Self
    where
        F: Fn(String, bool, Promotable, watch::Receiver<bool>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        Self {
            inner: Arc::new(Mutex::new(Inner { executions: HashMap::new(), next_generation: 0 })),
            drain: Arc::new(move |id, force, promotable, stopped| Box::pin(drain(id, force, promotable, stopped))),
            bus: None,
            handle: tokio::runtime::Handle::try_current().ok(),
        }
    }

    pub(super) fn with_bus(mut self, bus: super::event_bus::EventBus) -> Self {
        self.bus = Some(bus);
        self
    }

    /// Snapshot of the session IDs this process is executing right now (its `active` set).
    pub(super) async fn active(&self) -> Vec<String> {
        let inner = self.inner.lock().await;
        let mut ids: Vec<String> = inner.executions.keys().cloned().collect();
        ids.sort();
        ids
    }

    pub(super) async fn is_active(&self, session_id: &str) -> bool {
        self.inner.lock().await.executions.contains_key(session_id)
    }

    /// Ring the doorbell: an idle session starts an execution; an active one drains again before
    /// settling. Repeated wakes coalesce to the widest scope (`input` subsumes `steer`).
    pub(super) async fn wake(&self, session_id: &str, scope: Promotable) {
        let mut inner = self.inner.lock().await;
        if let Some(execution) = inner.executions.get_mut(session_id) {
            execution.pending_wake = Some(execution.pending_wake.map_or(scope, |pending| pending.wider(scope)));
            return;
        }
        self.start_locked(&mut inner, session_id, false, scope);
    }

    /// Ring the doorbell as a TS `Continue`: start (or re-drain) even when no inbox item
    /// is promotable, so a visible skill/synthetic message gets its model step.
    pub(super) async fn wake_continued(&self, session_id: &str) {
        let mut inner = self.inner.lock().await;
        if let Some(execution) = inner.executions.get_mut(session_id) {
            execution.pending_wake =
                Some(execution.pending_wake.map_or(Promotable::Steer, |pending| pending.wider(Promotable::Steer)));
            execution.force_next = true;
            return;
        }
        self.start_locked(&mut inner, session_id, true, Promotable::Steer);
    }

    /// Resolve once this process owns no execution for the session. Returns at once when idle and
    /// never starts work. Covers successor executions started by a late doorbell.
    pub(super) async fn await_idle(&self, session_id: &str) {
        loop {
            let receiver = {
                let inner = self.inner.lock().await;
                inner.executions.get(session_id).map(|execution| execution.stopped.subscribe())
            };
            let Some(mut receiver) = receiver else { return };
            // Wait until this generation settles (its entry leaves the map). `wait_for` also
            // fires when the sender is dropped at settle, and a settle that already happened
            // before this waiter subscribed still shows up as an inactive session below.
            let _ = receiver.wait_for(|stopped| *stopped).await;
            if !self.is_active(session_id).await {
                return;
            }
            // Interrupted but not yet settled: do not spin on an already-true flag.
            tokio::task::yield_now().await;
        }
    }

    /// Stop the active execution and clear its doorbell. No-op when idle. Returns whether an
    /// active execution was interrupted. The drain loop wakes, skips redraining, and settles.
    /// With `resume`, a steer doorbell is claimed for the successor started at settle, so pending
    /// steered input still runs while queued prompts stay parked — mirroring TS
    /// `SessionExecution.interrupt(..., { resume })`.
    pub(super) async fn interrupt(&self, session_id: &str, resume: bool) -> bool {
        let mut inner = self.inner.lock().await;
        let Some(execution) = inner.executions.get_mut(session_id) else { return false };
        if *execution.stopped.borrow() {
            return false;
        }
        execution.pending_wake = resume.then_some(Promotable::Steer);
        let _ = execution.stopped.send(true);
        true
    }

    fn start_locked(&self, inner: &mut Inner, session_id: &str, force: bool, scope: Promotable) {
        inner.next_generation += 1;
        let generation = inner.next_generation;
        let (stopped, _receiver) = watch::channel(false);
        // Registered in the map before the task spawns, mirroring the TypeScript leading yield:
        // `session.active` sees the session before the first drain completes.
        inner.executions.insert(
            session_id.to_owned(),
            Execution { generation, stopped: stopped.clone(), pending_wake: None, force_next: false },
        );
        if let Some(bus) = &self.bus {
            super::event_bus::publish_execution_started(bus, session_id);
        }
        let coordinator = self.clone();
        let key = session_id.to_owned();
        let run = async move { coordinator.run_execution(key, generation, force, scope, stopped).await };
        match &self.handle {
            Some(handle) => {
                handle.spawn(run);
            }
            None => {
                tokio::spawn(run);
            }
        }
    }

    async fn run_execution(
        &self,
        session_id: String,
        generation: u64,
        force: bool,
        scope: Promotable,
        stopped: watch::Sender<bool>,
    ) {
        let mut receiver = stopped.subscribe();
        let mut outcome = (self.drain)(session_id.clone(), force, scope, stopped.subscribe()).await;
        loop {
            if outcome.is_err() || *stopped.borrow() {
                break;
            }
            let Some(next) = self.take_pending(&session_id, generation).await else { break };
            let forced = self.take_force(&session_id, generation).await;
            outcome = (self.drain)(session_id.clone(), forced, next, stopped.subscribe()).await;
        }
        let _ = &mut receiver;
        self.settle(&session_id, generation).await;
    }

    async fn take_force(&self, session_id: &str, generation: u64) -> bool {
        let mut inner = self.inner.lock().await;
        let Some(execution) = inner.executions.get_mut(session_id) else { return false };
        if execution.generation != generation {
            return false;
        }
        std::mem::replace(&mut execution.force_next, false)
    }

    async fn take_pending(&self, session_id: &str, generation: u64) -> Option<Promotable> {
        let mut inner = self.inner.lock().await;
        let execution = inner.executions.get_mut(session_id)?;
        if execution.generation != generation || *execution.stopped.borrow() {
            return None;
        }
        execution.pending_wake.take()
    }

    async fn settle(&self, session_id: &str, generation: u64) {
        let mut inner = self.inner.lock().await;
        let Some(execution) = inner.executions.get_mut(session_id) else { return };
        if execution.generation != generation {
            return;
        }
        let pending = execution.pending_wake.take();
        // Always retire this generation. A doorbell rung after the loop decided to end (or
        // claimed by `interrupt(..., resume)`) starts a fresh successor under the same lock;
        // keeping the settled entry would leave the session registered with no task running.
        inner.executions.remove(session_id);
        if let Some(scope) = pending {
            self.start_locked(&mut inner, session_id, false, scope);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn gated_coordinator() -> (Coordinator, watch::Sender<bool>) {
        let (gate, receiver) = watch::channel(false);
        let coordinator = Coordinator::new(move |_id, _force, _scope, _stopped| {
            let mut receiver = receiver.clone();
            async move {
                let _ = receiver.wait_for(|open| *open).await;
                Ok(())
            }
        });
        (coordinator, gate)
    }

    #[tokio::test]
    async fn wake_on_idle_session_appears_in_active_until_drain_settles() {
        let (coordinator, gate) = gated_coordinator();
        coordinator.wake("ses_a", Promotable::Input).await;
        assert_eq!(coordinator.active().await, ["ses_a"]);
        assert!(coordinator.is_active("ses_a").await);
        let _ = gate.send(true);
        coordinator.await_idle("ses_a").await;
        assert!(coordinator.active().await.is_empty());
        assert!(!coordinator.is_active("ses_a").await);
    }

    #[tokio::test]
    async fn concurrent_sessions_run_independently() {
        let coordinator = Coordinator::new(|_id, _force, _scope, _stopped| async move { Ok(()) });
        coordinator.wake("ses_b", Promotable::Input).await;
        coordinator.wake("ses_a", Promotable::Input).await;
        coordinator.await_idle("ses_a").await;
        coordinator.await_idle("ses_b").await;
        assert!(coordinator.active().await.is_empty());
    }

    #[tokio::test]
    async fn wake_during_drain_redrains_before_settling() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let coordinator = Coordinator::new(move |_id, _force, _scope, _stopped| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        coordinator.wake("ses_a", Promotable::Input).await;
        coordinator.wake("ses_a", Promotable::Steer).await;
        coordinator.await_idle("ses_a").await;
        assert!(coordinator.active().await.is_empty());
        assert!(seen.load(Ordering::SeqCst) >= 1);
    }

    #[tokio::test]
    async fn await_idle_on_idle_session_never_starts_work() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let coordinator = Coordinator::new(move |_id, _force, _scope, _stopped| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        coordinator.await_idle("ses_never").await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn interrupt_stops_the_drain_and_is_a_noop_when_idle() {
        let (coordinator, gate) = gated_coordinator();
        assert!(!coordinator.interrupt("ses_a", false).await);
        coordinator.wake("ses_a", Promotable::Input).await;
        assert!(coordinator.is_active("ses_a").await);
        assert!(coordinator.interrupt("ses_a", false).await);
        let _ = gate.send(true);
        coordinator.await_idle("ses_a").await;
        assert!(coordinator.active().await.is_empty());
    }

    #[tokio::test]
    async fn interrupt_with_resume_starts_a_steer_successor() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let coordinator = Coordinator::new(move |_id, _force, scope, mut stopped| {
            let calls = calls.clone();
            let held = calls.clone();
            async move {
                let order = calls.fetch_add(1, Ordering::SeqCst);
                if order == 0 {
                    // Hold open until an interrupt lands, like a gated model call.
                    let _ = stopped.wait_for(|stop| *stop).await;
                }
                let _ = held;
                let _ = scope;
                Ok(())
            }
        });
        coordinator.wake("ses_a", Promotable::Input).await;
        // Let the first drain enter its hold.
        tokio::task::yield_now().await;
        assert!(coordinator.interrupt("ses_a", true).await);
        coordinator.await_idle("ses_a").await;
        assert!(coordinator.active().await.is_empty());
        // First held drain + steer successor both ran.
        assert_eq!(seen.load(Ordering::SeqCst), 2);
    }
}
