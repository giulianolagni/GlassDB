//! Deterministic power-failure simulation.
//!
//! A fault is armed once and fires once, at a fixed step of
//! [`Database::commit`](crate::Database::commit). The database then returns
//! [`GlassError::SimulatedCrash`](crate::GlassError::SimulatedCrash) and
//! refuses further work: RAM is lost, and
//! [`Database::into_backends`](crate::Database::into_backends) hands back what
//! was on "disk".

/// Where the power goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    /// `BEGIN` and every `PAGE_WRITE` are logged; `COMMIT` is not.
    BeforeCommitSync,
    /// `COMMIT` is durable; the database file has not been touched.
    AfterCommitSyncBeforeDbFlush,
    /// The `COMMIT` frame is torn or bit-flipped before becoming durable.
    CorruptWalTail,
    /// Only some pages of a split or merge are logged. Stays armed through
    /// transactions that do not restructure the tree.
    MidSplit,
}

/// How [`FaultPoint::CorruptWalTail`] damages the last frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailDamage {
    /// Removes this many bytes from its end (at least one).
    Truncate(usize),
    /// Flips one bit of the byte `from_end` positions before the end.
    FlipBit {
        /// `1` is the last byte of the checksum.
        from_end: usize,
        /// Bit index, taken modulo 8.
        bit: u8,
    },
}

/// Holds at most one armed fault.
#[derive(Debug, Clone, Default)]
pub struct FaultInjector {
    armed: Option<FaultPoint>,
    damage: Option<TailDamage>,
}

impl FaultInjector {
    /// Arms `point`, replacing any armed fault.
    pub fn arm(&mut self, point: FaultPoint) {
        self.armed = Some(point);
        self.damage = None;
    }

    /// Arms [`FaultPoint::CorruptWalTail`] with a specific damage. Arming it
    /// through [`Self::arm`] tears off the last byte.
    pub fn arm_corrupt_tail(&mut self, damage: TailDamage) {
        self.armed = Some(FaultPoint::CorruptWalTail);
        self.damage = Some(damage);
    }

    /// Removes any armed fault.
    pub fn disarm(&mut self) {
        self.armed = None;
        self.damage = None;
    }

    /// The fault waiting to fire.
    pub fn armed(&self) -> Option<FaultPoint> {
        self.armed
    }

    /// Damage to apply when [`FaultPoint::CorruptWalTail`] fires.
    pub(crate) fn tail_damage(&self) -> TailDamage {
        self.damage.unwrap_or(TailDamage::Truncate(1))
    }

    /// Returns `true`, and disarms, if `point` is the armed fault.
    pub(crate) fn fire(&mut self, point: FaultPoint) -> bool {
        if self.armed == Some(point) {
            self.armed = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fires_once_and_only_at_its_point() {
        let mut faults = FaultInjector::default();
        faults.arm(FaultPoint::MidSplit);
        assert!(!faults.fire(FaultPoint::BeforeCommitSync));
        assert!(faults.fire(FaultPoint::MidSplit));
        assert!(!faults.fire(FaultPoint::MidSplit));
        faults.arm_corrupt_tail(TailDamage::Truncate(3));
        assert_eq!(faults.tail_damage(), TailDamage::Truncate(3));
        faults.disarm();
        assert_eq!(faults.armed(), None);
    }
}
