//! A single pending, short-lived in-memory image capability for the local panel.

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use orava_core::{ClipId, ContentHash};

use crate::state::SensitivePreviewSnapshot;
use tokio::sync::Semaphore;

const TTL: Duration = Duration::from_secs(12);

#[derive(Clone, Copy)]
struct Grant {
    clip: ClipId,
    nonce: ClipId,
    policy: SensitivePreviewSnapshot,
    expires: Instant,
    claimed: bool,
}

pub(crate) struct ImagePreviews {
    revision: AtomicU64,
    grant: Mutex<Option<Grant>>,
    pub(crate) thumbnails: Arc<Mutex<ThumbnailCache>>,
    pub(crate) thumbnail_worker: Semaphore,
}

impl Default for ImagePreviews {
    fn default() -> Self {
        Self {
            revision: AtomicU64::new(0),
            grant: Mutex::new(None),
            thumbnails: Arc::new(Mutex::new(ThumbnailCache::default())),
            thumbnail_worker: Semaphore::new(1),
        }
    }
}

const MAX_THUMB_ENTRIES: usize = 16;
const MAX_THUMB_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct ThumbnailCache {
    items: VecDeque<(ContentHash, Vec<u8>)>,
    bytes: usize,
    epoch: u64,
}

impl ThumbnailCache {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.items.clear();
        self.bytes = 0;
    }

    fn get(&mut self, epoch: u64, key: ContentHash) -> Option<Vec<u8>> {
        if self.epoch != epoch {
            return None;
        }
        let index = self.items.iter().position(|(k, _)| *k == key)?;
        let found = self.items.remove(index)?;
        let response = found.1.clone();
        self.items.push_back(found);
        Some(response)
    }

    fn put(&mut self, epoch: u64, key: ContentHash, thumb: &[u8]) {
        if self.epoch != epoch || thumb.len() > MAX_THUMB_BYTES {
            return;
        }
        if let Some(index) = self.items.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.items.remove(index)
        {
            self.bytes -= old.len();
        }
        while self.items.len() >= MAX_THUMB_ENTRIES || self.bytes + thumb.len() > MAX_THUMB_BYTES {
            let Some((_, evicted)) = self.items.pop_front() else {
                return;
            };
            self.bytes -= evicted.len();
        }
        self.bytes += thumb.len();
        self.items.push_back((key, thumb.to_vec()));
    }
}

pub(crate) fn compact_previews(
    cache: &Mutex<ThumbnailCache>,
    epoch: u64,
    source: Vec<u8>,
) -> Vec<u8> {
    use orava_platform::raster_preview::{is_thumbnail_candidate, make_compact_thumbnail};

    if !is_thumbnail_candidate(&source) {
        return source;
    }
    let key = ContentHash::compute(&source);
    if let Some(scaled) = cache.lock().ok().and_then(|mut c| c.get(epoch, key)) {
        return if scaled.is_empty() { source } else { scaled };
    }
    // An empty entry avoids repeatedly attempting to flatten transparent PNGs.
    let scaled = make_compact_thumbnail(&source);
    if let Ok(mut c) = cache.lock() {
        c.put(epoch, key, scaled.as_deref().unwrap_or_default());
    }
    scaled.unwrap_or(source)
}

impl ImagePreviews {
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(crate) fn clear_thumbnails(&self) {
        if let Ok(mut thumbs) = self.thumbnails.lock() {
            thumbs.clear();
        }
    }

    pub(crate) fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.clear_thumbnails();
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
    fn thumbnail_cache_is_bounded_and_rejects_stale_puts() {
        let previews = ImagePreviews::default();
        let epoch = {
            let mut cache = previews.thumbnails.lock().unwrap();
            let epoch = cache.epoch();
            for i in 0..24 {
                cache.put(epoch, ContentHash::compute(&[i]), &[12; 192 * 1024]);
            }
            assert!(cache.bytes <= MAX_THUMB_BYTES);
            assert!(cache.items.len() <= MAX_THUMB_ENTRIES);
            assert!(cache.get(epoch, ContentHash::compute(&[0])).is_none());
            assert!(cache.get(epoch, ContentHash::compute(&[23])).is_some());
            epoch
        };
        previews.invalidate();
        let mut cache = previews.thumbnails.lock().unwrap();
        cache.put(epoch, ContentHash::compute(&[56]), b"stale");
        assert!(cache.items.is_empty());
        assert_eq!(cache.bytes, 0);
        assert_ne!(cache.epoch(), epoch);
    }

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
