//! Shared request-start pacing and cooldown for one provider.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

#[derive(Default)]
struct State {
    last_start: Option<Instant>,
    cooldown: Option<Cooldown>,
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
}

impl RequestPacing {
    pub(super) fn new(spacing: Duration) -> Self {
        Self {
            spacing,
            state: Mutex::new(State::default()),
        }
    }

    pub(super) fn active_cooldown(&self) -> Result<Option<String>> {
        let state = self
            .state
            .lock()
            .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
        Ok(state.cooldown_reason(Instant::now()))
    }

    /// Reserves a request start or returns the active cooldown reason.
    pub(super) fn reserve(&self) -> Result<Option<String>> {
        // A worker releases the gate while waiting so a peer can publish a 429.
        (0..512)
            .find_map(|_| match self.reserve_once() {
                Ok(Reservation::Wait(duration)) => {
                    std::thread::sleep(duration);
                    None
                }
                Ok(Reservation::Start) => Some(Ok(None)),
                Ok(Reservation::Hold(reason)) => Some(Ok(Some(reason))),
                Err(error) => Some(Err(error)),
            })
            .ok_or_else(|| Error::Limit("request pacing wait exceeded its bound".into()))?
    }

    fn reserve_once(&self) -> Result<Reservation> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::Integrity("request pacing lock poisoned".into()))?;
        let now = Instant::now();
        if let Some(reason) = state.cooldown_reason(now) {
            return Ok(Reservation::Hold(reason));
        }
        if let Some(last) = state.last_start
            && let Some(delay) = self
                .spacing
                .checked_sub(now.saturating_duration_since(last))
            && !delay.is_zero()
        {
            return Ok(Reservation::Wait(delay));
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
        Ok(())
    }
}

enum Reservation {
    Start,
    Wait(Duration),
    Hold(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_gate_honors_spacing_and_does_not_shorten_cooldown() -> Result<()> {
        let gate = RequestPacing::new(Duration::from_secs(60));
        assert!(matches!(gate.reserve_once()?, Reservation::Start));
        assert!(matches!(gate.reserve_once()?, Reservation::Wait(_)));

        let later = Instant::now()
            .checked_add(Duration::from_secs(120))
            .ok_or_else(|| Error::Limit("test cooldown deadline".into()))?;
        gate.apply_cooldown(Some(later))?;
        gate.apply_cooldown(Some(Instant::now()))?;
        assert!(matches!(gate.reserve_once()?, Reservation::Hold(_)));

        gate.apply_cooldown(None)?;
        gate.apply_cooldown(Some(Instant::now()))?;
        assert!(matches!(gate.reserve_once()?, Reservation::Hold(_)));
        Ok(())
    }
}
