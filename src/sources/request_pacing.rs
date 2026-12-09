//! Shared request-start pacing and cooldown for one provider.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

const MAX_PACING_WAITERS: usize = 1024;
const MAX_WAIT_ITERATIONS: usize = 4096;

#[derive(Default)]
struct State {
    last_start: Option<Instant>,
    cooldown: Option<Cooldown>,
    next_ticket: u64,
    queue: VecDeque<u64>,
}

impl State {
    fn cooldown_reason(&self, now: Instant) -> Option<String> {
        match self.cooldown {
            Some(Cooldown::UntilRefreshEnds) => {
                Some("provider cooldown active for the remainder of this refresh".into())
            }
            Some(Cooldown::Until(until)) if until > now => {
                Some("provider cooldown active; request skipped without network access".into())
            }
            _ => None,
        }
    }
}

enum Cooldown {
    Until(Instant),
    UntilRefreshEnds,
}

pub(super) struct RequestPacing {
    spacing: Duration,
    state: Mutex<State>,
    condvar: Condvar,
}

struct QueueGuard<'a> {
    pacing: &'a RequestPacing,
    ticket: u64,
    active: bool,
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(mut state) = self.pacing.state.lock() {
            if let Some(pos) = state.queue.iter().position(|t| *t == self.ticket) {
                state.queue.remove(pos);
            }
            self.pacing.condvar.notify_all();
        }
    }
}

impl RequestPacing {
    pub(super) fn new(spacing: Duration) -> Self {
        Self {
            spacing,
            state: Mutex::new(State::default()),
            condvar: Condvar::new(),
        }
    }

    pub(super) fn active_cooldown(&self) -> Result<Option<String>> {
        let state = self
            .state
            .lock()
            .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
        Ok(state.cooldown_reason(Instant::now()))
    }

    /// Reserves a request start in FIFO ticket order or returns the active cooldown reason.
    pub(super) fn reserve(&self) -> Result<Option<String>> {
        let mut guard = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
            if let Some(reason) = state.cooldown_reason(Instant::now()) {
                return Ok(Some(reason));
            }
            if state.queue.len() >= MAX_PACING_WAITERS {
                return Err(Error::Limit("request pacing waiter queue is full".into()));
            }
            let ticket = state.next_ticket;
            state.next_ticket = ticket
                .checked_add(1)
                .ok_or_else(|| Error::Limit("request pacing ticket overflow".into()))?;
            state.queue.push_back(ticket);
            QueueGuard {
                pacing: self,
                ticket,
                active: true,
            }
        };

        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
        for _ in 0..MAX_WAIT_ITERATIONS {
            let now = Instant::now();
            if let Some(reason) = state.cooldown_reason(now) {
                drop(state);
                return Ok(Some(reason));
            }
            if state.queue.front() == Some(&guard.ticket) {
                if let Some(last) = state.last_start
                    && let Some(delay) = self
                        .spacing
                        .checked_sub(now.saturating_duration_since(last))
                    && !delay.is_zero()
                {
                    let (next_state, _) = self
                        .condvar
                        .wait_timeout(state, delay)
                        .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
                    state = next_state;
                    continue;
                }
                state.last_start = Some(now);
                state.queue.pop_front();
                guard.active = false;
                self.condvar.notify_all();
                return Ok(None);
            }
            let wait_slice = self.spacing.max(Duration::from_millis(50));
            let (next_state, _) = self
                .condvar
                .wait_timeout(state, wait_slice)
                .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
            state = next_state;
        }
        drop(state);
        Err(Error::Limit(
            "request pacing wait exceeded its bound".into(),
        ))
    }

    #[cfg(test)]
    fn reserve_once(&self) -> Result<Reservation> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
        let now = Instant::now();
        if state.cooldown_reason(now).is_some() {
            return Ok(Reservation::Hold);
        }
        if !state.queue.is_empty() {
            return Ok(Reservation::Wait);
        }
        if let Some(last) = state.last_start
            && let Some(delay) = self
                .spacing
                .checked_sub(now.saturating_duration_since(last))
            && !delay.is_zero()
        {
            return Ok(Reservation::Wait);
        }
        state.last_start = Some(now);
        Ok(Reservation::Start)
    }

    pub(super) fn apply_cooldown(&self, until: Option<Instant>) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
        state.cooldown = Some(match (state.cooldown.take(), until) {
            (Some(Cooldown::UntilRefreshEnds), _) | (_, None) => Cooldown::UntilRefreshEnds,
            (Some(Cooldown::Until(previous)), Some(next)) => Cooldown::Until(previous.max(next)),
            (None, Some(next)) => Cooldown::Until(next),
        });
        self.condvar.notify_all();
        Ok(())
    }
}

#[cfg(test)]
enum Reservation {
    Start,
    Wait,
    Hold,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_gate_honors_spacing_and_does_not_shorten_cooldown() -> Result<()> {
        let gate = RequestPacing::new(Duration::from_secs(60));
        assert!(matches!(gate.reserve_once()?, Reservation::Start));
        assert!(matches!(gate.reserve_once()?, Reservation::Wait));

        let later = Instant::now()
            .checked_add(Duration::from_secs(120))
            .ok_or_else(|| Error::Limit("test cooldown deadline".into()))?;
        gate.apply_cooldown(Some(later))?;
        gate.apply_cooldown(Some(Instant::now()))?;
        assert!(matches!(gate.reserve_once()?, Reservation::Hold));
        assert!(gate.active_cooldown()?.is_some());
        Ok(())
    }

    #[test]
    fn queued_waiter_wakes_immediately_when_cooldown_applied() -> Result<()> {
        let gate = std::sync::Arc::new(RequestPacing::new(Duration::from_secs(30)));
        assert!(gate.reserve()?.is_none());
        let waiter_gate = std::sync::Arc::clone(&gate);
        let handle = std::thread::spawn(move || waiter_gate.reserve());
        std::thread::sleep(Duration::from_millis(25));
        let started = Instant::now();
        gate.apply_cooldown(None)?;
        let waited = handle
            .join()
            .map_err(|_| Error::Integrity("waiter panicked".into()))??;
        assert!(waited.is_some());
        assert!(started.elapsed() < Duration::from_secs(2));
        Ok(())
    }
}
