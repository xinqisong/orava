//! A single pending, short-lived in-memory image capability for the local panel.

use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use orava_core::ClipId;

use crate::state::SensitivePreviewSnapshot;

const TTL: Duration = Duration::from_secs(12);

#[derive(Clone, Copy)]
struct Grant {
    clip: ClipId,
    nonce: ClipId,
    policy: SensitivePreviewSnapshot,
    expires: Instant,
    claimed: bool,
}

#[derive(Default)]
pub(crate) struct ImagePreviews {
    revision: AtomicU64,
    grant: Mutex<Option<Grant>>,
}

impl ImagePreviews {
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(crate) fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut grant) = self.grant.lock() {
            *grant = None;
        }
    }

    pub(crate) fn issue(
        &self,
        clip: ClipId,
        nonce: ClipId,
        policy: SensitivePreviewSnapshot,
        revision: u64,
    ) -> bool {
        let Ok(mut grant) = self.grant.lock() else {
            return false;
        };
        if self.revision() != revision {
            return false;
        }
        *grant = Some(Grant {
            clip,
            nonce,
            policy,
            expires: Instant::now() + TTL,
            claimed: false,
        });
        true
    }

    pub(crate) fn claim(
        &self,
        clip: ClipId,
        nonce: ClipId,
        policy: SensitivePreviewSnapshot,
    ) -> bool {
        let Ok(mut active) = self.grant.lock() else {
            return false;
        };
        let Some(grant) = active.as_mut() else {
            return false;
        };
        if grant.clip != clip
            || grant.nonce != nonce
            || grant.policy != policy
            || grant.expires <= Instant::now()
            || grant.claimed
        {
            return false;
        }
        grant.claimed = true;
        true
    }

    /// Returns false if the panel dismissed/changed the image while the read was pending.
    pub(crate) fn finish(&self, nonce: ClipId) -> bool {
        let Ok(mut active) = self.grant.lock() else {
            return false;
        };
        if !active.as_ref().is_some_and(|p| p.nonce == nonce) {
            return false;
        }
        active
            .take()
            .is_some_and(|p| p.claimed && p.expires > Instant::now())
    }

    pub(crate) fn revoke(&self, nonce: ClipId) {
        if let Ok(mut active) = self.grant.lock()
            && active.as_ref().is_some_and(|p| p.nonce == nonce)
        {
            *active = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SensitivePreviewPolicy;

    #[test]
    fn capabilities_are_item_bound_single_use_and_revocable() {
        let gate = ImagePreviews::default();
        let setting = SensitivePreviewPolicy::new(false);
        let policy = setting.snapshot();
        let clip = ClipId::new_v7(1);
        let other = ClipId::new_v7(2);
        let token = ClipId::new_v7(3);
        assert!(gate.issue(clip, token, policy, gate.revision()));
        assert!(!gate.claim(other, token, policy));
        assert!(gate.claim(clip, token, policy));
        assert!(!gate.claim(clip, token, policy));
        gate.revoke(token);
        assert!(!gate.finish(token));

        assert!(gate.issue(clip, token, policy, gate.revision()));
        assert!(gate.claim(clip, token, policy));
        assert!(gate.finish(token));
        assert!(!gate.claim(clip, token, policy));
    }

    #[test]
    fn stale_policy_revision_and_expired_grants_fail_closed() {
        let gate = ImagePreviews::default();
        let policy = SensitivePreviewPolicy::new(false);
        let prev = policy.snapshot();
        let revision = gate.revision();
        let clip = ClipId::new_v7(1);
        let token = ClipId::new_v7(2);
        assert!(gate.issue(clip, token, prev, revision));
        policy.publish(true);
        policy.publish(false);
        assert!(!gate.claim(clip, token, policy.snapshot()));
        gate.invalidate();
        assert!(!gate.issue(clip, token, prev, revision));

        let now = policy.snapshot();
        assert!(gate.issue(clip, token, now, gate.revision()));
        gate.grant.lock().unwrap().as_mut().unwrap().expires = Instant::now();
        assert!(!gate.claim(clip, token, now));
    }
}
