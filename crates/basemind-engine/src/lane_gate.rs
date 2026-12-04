//! One admission lane: a bounded set of slots for a class of expensive calls, and an overflow pool
//! that abandoned work moves to.
//!
//! The permit logic of a daemon's admission, without a runtime (ADR-0039): [`Lane::try_claim`] takes a
//! slot if one is free, and a [`Claim`] that is [abandoned](Claim::abandon) trades its slot for one of
//! the overflow pool, so work its caller gave up on stops holding a slot of the lane while it winds
//! down. The overflow pool is as large as the lane, so hung work cannot pile up without bound. The
//! host owns the waiting: it retries [`Lane::try_claim`] when the wake-up passed to
//! [`Lane::with_release_hook`] fires.

use std::sync::{Mutex, PoisonError};

use crate::permit_gate::{Permit, PermitGate};

/// A lane of `limit` slots and an overflow pool of the same size.
#[derive(Debug, Clone)]
pub struct Lane {
    slots: PermitGate,
    overflow: PermitGate,
}

/// What a lane reports about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneUsage {
    /// The number of slots.
    pub limit: usize,
    /// Slots taken now.
    pub in_use: usize,
}

impl Lane {
    /// A lane of `limit` slots, with zero raised to one.
    pub fn new(limit: usize) -> Self {
        Self {
            slots: PermitGate::new(limit),
            overflow: PermitGate::new(limit),
        }
    }

    /// A lane whose slots call `on_release` after each is freed, whether by a dropped claim or by an
    /// abandoned one trading its slot for an overflow slot.
    pub fn with_release_hook(limit: usize, on_release: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            slots: PermitGate::with_release_hook(limit, on_release),
            overflow: PermitGate::new(limit),
        }
    }

    /// A claim on a slot if one is free now.
    pub fn try_claim(&self) -> Option<Claim> {
        self.slots.try_acquire().map(|permit| Claim {
            state: Mutex::new(ClaimState {
                permit,
                overflow: Some(self.overflow.clone()),
            }),
        })
    }

    /// The lane's size and the slots taken now.
    pub fn usage(&self) -> LaneUsage {
        LaneUsage {
            limit: self.slots.limit(),
            in_use: self.slots.in_use(),
        }
    }
}

/// A slot of a [`Lane`], freed on drop.
#[derive(Debug)]
pub struct Claim {
    state: Mutex<ClaimState>,
}

#[derive(Debug)]
struct ClaimState {
    permit: Permit,
    overflow: Option<PermitGate>,
}

impl Claim {
    /// Trade the lane slot for one of the overflow pool, once. When the pool is full the claim keeps
    /// its lane slot and a later call tries again.
    pub fn abandon(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(overflow) = state.overflow.take() else {
            return;
        };
        match overflow.try_acquire() {
            Some(slot) => drop(std::mem::replace(&mut state.permit, slot)),
            None => state.overflow = Some(overflow),
        }
    }
}

#[cfg(test)]
#[path = "lane_gate_tests.rs"]
mod tests;
