//! Fail-closed, metadata-only authorization for an explicitly selected clipboard snapshot.
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Window {
    baseline: u32,
    expires: Instant,
}

#[derive(Default)]
struct Gate {
    active: Option<Window>,
    excluded_through: Option<u32>,
}

static GATE: Mutex<Gate> = Mutex::new(Gate {
    active: None,
    excluded_through: None,
});

fn is_after(sequence: u32, earlier: u32) -> bool {
    let difference = sequence.wrapping_sub(earlier);
    difference != 0 && difference < (1 << 31)
}

impl Gate {
    fn advance(&mut self, sequence: u32, now: Instant) {
        if self.active.is_some_and(|w| w.expires <= now) {
            self.active = None;
            self.excluded_through = Some(sequence);
        }
    }

    fn can_publish(&mut self, initial: u32, current: u32, now: Instant) -> bool {
        initial != 0 && initial == current && !self.is_suppressed(current, now)
    }

    fn is_suppressed(&mut self, sequence: u32, now: Instant) -> bool {
        self.advance(sequence, now);
        self.active.is_some()
            || self
                .excluded_through
                .is_some_and(|last| !is_after(sequence, last))
    }
}

/// A native read may only be queued if it still refers to the original OS
/// clipboard generation, and that generation was not consumed in private mode.
pub(super) fn can_publish(initial: u32, current: u32) -> bool {
    GATE.lock()
        .is_ok_and(|mut gate| gate.can_publish(initial, current, Instant::now()))
}
pub(super) fn suppressed(sequence: u32) -> bool {
    if sequence == 0 {
        return true;
    }
    GATE.lock().map_or(true, |mut gate| {
        gate.is_suppressed(sequence, Instant::now())
    })
}

pub fn arm_private_clipboard() -> Option<u32> {
    super::with_open_clipboard(|| {
        let mut gate = GATE.lock().ok()?;
        let now = Instant::now();
        let baseline = super::clipboard_sequence();
        if baseline == 0 {
            return None;
        }
        gate.advance(baseline, now);
        if gate.active.is_some() {
            return None;
        }
        gate.active = Some(Window {
            baseline,
            expires: now + Duration::from_secs(60),
        });
        Some(baseline)
    })
}

pub fn disarm_private_clipboard() {
    // Keep the gate armed on lock/clipboard failure rather than letting a secret be indexed.
    let _ = super::with_open_clipboard(|| {
        let mut gate = GATE.lock().ok()?;
        let sequence = super::clipboard_sequence();
        if sequence != 0 && gate.active.take().is_some() {
            gate.excluded_through = Some(sequence);
        }
        Some(())
    });
}
pub(super) fn authorizes(sequence: u32, baseline: u32) -> bool {
    GATE.lock().is_ok_and(|gate| {
        sequence != 0
            && gate.active.is_some_and(|window| {
                window.baseline == baseline
                    && window.expires > Instant::now()
                    && is_after(sequence, baseline)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_and_overlapping_sequences_never_reach_capture_sink() {
        use std::cell::RefCell;
        let t = Instant::now();
        let queued = RefCell::new(Vec::new());
        let mut gate = Gate::default();
        let baseline = 10;
        let publish = |gate: &mut Gate, started, observed, at| {
            if gate.can_publish(started, observed, at) {
                queued.borrow_mut().push(observed);
            }
        };
        publish(&mut gate, baseline, baseline, t);
        gate.active = Some(Window {
            baseline,
            expires: t + Duration::from_secs(60),
        });
        // Read straddled arming / the next copy; the old read cannot carry new data.
        publish(&mut gate, baseline, 11, t);
        // Reads made during arm and on expiry with an unchanged clipboard are suppressed.
        publish(&mut gate, 11, 11, t);
        publish(&mut gate, 11, 11, t + Duration::from_secs(61));
        publish(&mut gate, 12, 12, t + Duration::from_secs(62));
        assert_eq!(*queued.borrow(), vec![10, 12]);
    }

    #[test]
    fn private_gate_preserves_suppression_after_expiry_and_handles_sequence_wrap() {
        let now = Instant::now();
        let mut gate = Gate {
            active: Some(Window {
                baseline: u32::MAX - 2,
                expires: now + Duration::from_secs(5),
            }),
            excluded_through: None,
        };
        assert!(gate.is_suppressed(u32::MAX - 1, now));
        assert!(gate.is_suppressed(1, now + Duration::from_secs(6)));
        assert!(gate.is_suppressed(u32::MAX, now + Duration::from_secs(6)));
        assert!(gate.is_suppressed(1, now + Duration::from_secs(6)));
        assert!(!gate.is_suppressed(2, now + Duration::from_secs(6)));
    }
}
