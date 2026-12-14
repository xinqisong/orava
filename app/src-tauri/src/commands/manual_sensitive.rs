use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use orava_core::DeviceId;
use orava_store::{DeviceRecord, Store};
use orava_sync::DeviceIdentity;
use serde::Serialize;
use specta::Type;
use tauri::{AppHandle, Emitter, State, WebviewWindow};

use crate::error::IpcError;
use crate::state::{AppSettings, AppState, current_unix_ms};

const TTL: Duration = Duration::from_secs(60);
const INBOX_MAX: usize = 4;

struct Draft {
    id: String,
    target: DeviceId,
    baseline: u32,
    confirmation: Option<(String, u32)>,
    sending: bool,
    revoked: bool,
    expires: Instant,
}
impl Draft {
    fn consume(&mut self, token: &str, now: Instant) -> Option<u32> {
        if self.revoked || self.sending || now >= self.expires {
            return None;
        }
        let (_, sequence) = self.confirmation.take_if(|(id, _)| id == token)?;
        self.sending = true;
        Some(sequence)
    }
}
struct Inbox {
    id: String,
    sender: DeviceId,
    name: String,
    text: String,
    expires: Instant,
}
#[derive(Default)]
struct Inner {
    draft: Option<Draft>,
    inbox: VecDeque<Inbox>,
    offered: BTreeMap<(DeviceId, u64), Instant>,
    last_offer: BTreeMap<DeviceId, Instant>,
    epoch: u64,
}
#[derive(Clone)]
pub(crate) struct PrivateTransfers(
    Arc<Mutex<Inner>>,
    tokio::sync::watch::Sender<u64>,
    Arc<tokio::sync::Mutex<()>>,
);

impl Default for PrivateTransfers {
    fn default() -> Self {
        Self(
            Arc::new(Mutex::new(Inner::default())),
            tokio::sync::watch::channel(0).0,
            Arc::new(tokio::sync::Mutex::new(())),
        )
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PrivateSessionDto {
    session_id: String,
    target_name: String,
    expires_at_ms: f64,
}
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PrivateConfirmationDto {
    confirmation_id: String,
    target_name: String,
    expires_at_ms: f64,
}
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PrivateInboxDto {
    inbox_id: String,
    sender_name: String,
    expires_at_ms: f64,
}
#[derive(Serialize, Type)]
pub struct PrivateSendDto {
    accepted: bool,
}

fn expires_at(end: Instant) -> f64 {
    (current_unix_ms() as u128 + end.saturating_duration_since(Instant::now()).as_millis()) as f64
}
fn id() -> String {
    DeviceIdentity::generate().device_id().to_hex()
}
fn err(code: &str) -> IpcError {
    IpcError::Platform(code.to_owned())
}
fn enabled(settings: &RwLock<AppSettings>) -> bool {
    cfg!(windows)
        && settings
            .read()
            .is_ok_and(|s| s.sync_enabled && s.manual_sensitive_enabled)
}
fn app_allowed(settings: &RwLock<AppSettings>, source: &str) -> bool {
    settings.read().is_ok_and(|s| {
        s.sync_enabled
            && s.manual_sensitive_enabled
            && !orava_core::source_is_ignored(source, &s.ignored_apps)
    })
}
async fn peer(store: &Store, who: DeviceId, send: bool) -> Option<DeviceRecord> {
    let rec = store.get_device(who).await.ok().flatten()?;
    (rec.trusted
        && if send {
            rec.sync_mode.allows_send()
        } else {
            rec.sync_mode.allows_recv()
        })
    .then_some(rec)
}

impl PrivateTransfers {
    pub(crate) fn while_no_private_draft(&self, write: impl FnOnce()) {
        if let Ok(inner) = self.0.lock()
            && inner.draft.is_none()
        {
            write();
        }
    }
    pub(crate) async fn lock_policy(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.2.lock().await
    }

    /// Revocation changes authorization, never the promised capture hold.
    fn revoke(&self, only: Option<DeviceId>, send: bool, recv: bool) -> (Option<String>, bool) {
        let Ok(mut inner) = self.0.lock() else {
            return (None, false);
        };
        let revoked = if send {
            inner
                .draft
                .as_mut()
                .filter(|draft| !draft.revoked && only.is_none_or(|peer| draft.target == peer))
                .map(|draft| {
                    draft.revoked = true;
                    draft.confirmation = None;
                    draft.id.clone()
                })
        } else {
            None
        };
        if revoked.is_some() {
            inner.epoch = inner.epoch.wrapping_add(1);
            self.1.send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
        let old_len = inner.inbox.len();
        if recv {
            inner
                .inbox
                .retain(|item| only.is_some_and(|peer| peer != item.sender));
            inner
                .offered
                .retain(|(sender, _), _| only.is_some_and(|peer| peer != *sender));
            inner
                .last_offer
                .retain(|sender, _| only.is_some_and(|peer| peer != *sender));
        }
        (revoked, inner.inbox.len() != old_len)
    }

    pub(crate) fn notify_revoked(
        &self,
        app: &AppHandle,
        only: Option<DeviceId>,
        send: bool,
        recv: bool,
    ) {
        let (session, inbox_changed) = self.revoke(only, send, recv);
        if let Some(session) = session {
            let _ = app.emit("manual_sensitive_revoked", session);
        }
        if inbox_changed {
            let _ = app.emit("manual_sensitive_changed", ());
        }
    }

    /// A generic topology event is not a revocation. Recheck only represented peers.
    pub(crate) async fn reconcile_peers(&self, app: &AppHandle, store: &Store) {
        let _policy = self.lock_policy().await;
        let (target, incoming) = {
            let Ok(inner) = self.0.lock() else {
                return;
            };
            let target = inner
                .draft
                .as_ref()
                .filter(|d| !d.revoked)
                .map(|d| d.target);
            let incoming: std::collections::BTreeSet<_> = inner
                .inbox
                .iter()
                .map(|i| i.sender)
                .chain(inner.offered.keys().map(|(sender, _)| *sender))
                .collect();
            (target, incoming)
        };
        if let Some(target) = target
            && peer(store, target, true).await.is_none()
        {
            self.notify_revoked(app, Some(target), true, false);
        }
        for sender in incoming {
            if peer(store, sender, false).await.is_none() {
                self.notify_revoked(app, Some(sender), false, true);
            }
        }
    }

    pub(crate) fn receiver(
        &self,
        app: AppHandle,
        store: Store,
        settings: Arc<RwLock<AppSettings>>,
    ) -> orava_net::PrivateTextHandler {
        let this = self.clone();
        Arc::new(move |who, offer_id, text| {
            let this = this.clone();
            let app = app.clone();
            let store = store.clone();
            let settings = settings.clone();
            Box::pin(async move {
                if !enabled(&settings) {
                    return false;
                }
                let _policy = this.lock_policy().await;
                let Some(dev) = peer(&store, who, false).await else {
                    return false;
                };
                let now = Instant::now();
                let new_id = {
                    let Ok(mut inner) = this.0.lock() else {
                        return false;
                    };
                    if !enabled(&settings) {
                        return false;
                    }
                    inner.inbox.retain(|item| item.expires > now);
                    inner.offered.retain(|_, accepted| {
                        now.duration_since(*accepted) < Duration::from_secs(10)
                    });
                    inner
                        .last_offer
                        .retain(|_, last| now.duration_since(*last) < Duration::from_secs(4));
                    if inner.inbox.len() >= INBOX_MAX {
                        return false;
                    }
                    if let Some(text) = text {
                        // Offer and payload must match a current authenticated offer.
                        if inner.offered.remove(&(who, offer_id)).is_none() {
                            return false;
                        }
                        let new_id = id();
                        inner.inbox.push_back(Inbox {
                            id: new_id.clone(),
                            sender: who,
                            name: dev.name,
                            text,
                            expires: now + TTL,
                        });
                        new_id
                    } else {
                        if inner.last_offer.contains_key(&who)
                            || inner.offered.len() >= INBOX_MAX
                            || inner.last_offer.len() >= 64
                        {
                            return false;
                        }
                        inner.offered.insert((who, offer_id), now);
                        inner.last_offer.insert(who, now);
                        return true;
                    }
                };
                let _ = app.emit("manual_sensitive_changed", ());
                let cache = Arc::downgrade(&this.0);
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(TTL).await;
                    if let Some(cache) = cache.upgrade()
                        && let Ok(mut inner) = cache.lock()
                    {
                        inner.inbox.retain(|item| item.id != new_id);
                    }
                    let _ = app.emit("manual_sensitive_changed", ());
                });
                true
            })
        })
    }
}

#[cfg(windows)]
fn disarm() {
    orava_platform::disarm_private_clipboard();
}
#[cfg(not(windows))]
fn disarm() {}

#[tauri::command]
pub async fn manual_sensitive_begin(
    state: State<'_, AppState>,
    peer_id: String,
) -> Result<PrivateSessionDto, IpcError> {
    if !enabled(&state.settings) {
        return Err(err("unavailable"));
    }
    let target = DeviceId::from_hex(&peer_id)
        .filter(|p| *p != state.sync.engine.local_id())
        .ok_or_else(|| err("rejected"))?;
    let dev = peer(&state.store, target, true)
        .await
        .ok_or_else(|| err("rejected"))?;
    let this = state.sync.private.clone();
    let session_id = id();
    let expires = Instant::now() + TTL;
    {
        let mut inner = this.0.lock().map_err(|_| err("unavailable"))?;
        if !enabled(&state.settings) || inner.draft.is_some() {
            return Err(err("unavailable"));
        }
        #[cfg(windows)]
        let baseline = orava_platform::arm_private_clipboard().ok_or_else(|| err("unavailable"))?;
        #[cfg(not(windows))]
        let baseline = 0;
        inner.draft = Some(Draft {
            id: session_id.clone(),
            target,
            baseline,
            confirmation: None,
            sending: false,
            revoked: false,
            expires,
        });
    }
    let expired_session = session_id.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(TTL).await;
        let _ = cancel(&this, &expired_session);
    });
    Ok(PrivateSessionDto {
        session_id,
        target_name: dev.name,
        expires_at_ms: expires_at(expires),
    })
}

#[tauri::command]
pub async fn manual_sensitive_prepare(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: String,
) -> Result<PrivateConfirmationDto, IpcError> {
    if !enabled(&state.settings) {
        return Err(err("unavailable"));
    }
    let (target, baseline, expires) = {
        let inner = state
            .sync
            .private
            .0
            .lock()
            .map_err(|_| err("unavailable"))?;
        let d = inner
            .draft
            .as_ref()
            .filter(|d| d.id == session_id && !d.sending && d.expires > Instant::now())
            .ok_or_else(|| err("expired"))?;
        if d.revoked {
            return Err(err("revoked"));
        }
        (d.target, d.baseline, d.expires)
    };
    let Some(dev) = peer(&state.store, target, true).await else {
        state
            .sync
            .private
            .notify_revoked(&app, Some(target), true, false);
        return Err(err("revoked"));
    };
    #[cfg(windows)]
    let sequence = orava_platform::prepare_private_clipboard(baseline, |source| {
        app_allowed(&state.settings, source)
    })
    .ok_or_else(|| err("protected_or_unavailable"))?;
    #[cfg(not(windows))]
    let sequence = baseline;
    let confirmation_id = id();
    let mut inner = state
        .sync
        .private
        .0
        .lock()
        .map_err(|_| err("unavailable"))?;
    let d = inner
        .draft
        .as_mut()
        .filter(|d| d.id == session_id && !d.sending && d.expires > Instant::now())
        .ok_or_else(|| err("expired"))?;
    if d.revoked {
        return Err(err("revoked"));
    }
    d.confirmation = Some((confirmation_id.clone(), sequence));
    Ok(PrivateConfirmationDto {
        confirmation_id,
        target_name: dev.name,
        expires_at_ms: expires_at(expires),
    })
}

fn cancel(transfers: &PrivateTransfers, session_id: &str) -> Result<(), IpcError> {
    end_session(transfers, session_id, true)
}

fn end_session(
    transfers: &PrivateTransfers,
    session_id: &str,
    allow_revoked: bool,
) -> Result<(), IpcError> {
    let mut inner = transfers.0.lock().map_err(|_| err("unavailable"))?;
    if inner
        .draft
        .as_ref()
        .is_some_and(|d| d.id == session_id && (allow_revoked || !d.revoked))
    {
        inner.draft = None;
        transfers
            .1
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        disarm();
    }
    Ok(())
}

#[tauri::command]
pub fn manual_sensitive_cancel(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<(), IpcError> {
    cancel(&state.sync.private, &session_id)
}

#[tauri::command]
pub async fn manual_sensitive_confirm(
    app: AppHandle,
    state: State<'_, AppState>,
    confirmation_id: String,
) -> Result<PrivateSendDto, IpcError> {
    if !enabled(&state.settings) {
        return Err(err("unavailable"));
    }
    let this = state.sync.private.clone();
    let mut cancelled = this.1.subscribe();
    let (session_id, target, baseline, sequence, epoch) = {
        let mut inner = this.0.lock().map_err(|_| err("unavailable"))?;
        let epoch = inner.epoch;
        let d = inner
            .draft
            .as_mut()
            .filter(|d| d.expires > Instant::now())
            .ok_or_else(|| err("expired"))?;
        if d.revoked {
            return Err(err("revoked"));
        }
        let sequence = d
            .consume(&confirmation_id, Instant::now())
            .ok_or_else(|| err("expired"))?;
        (d.id.clone(), d.target, d.baseline, sequence, epoch)
    };
    let invalid_snapshot = std::sync::atomic::AtomicBool::new(false);
    let send_result = async {
        if peer(&state.store, target, true).await.is_none() {
            this.notify_revoked(&app, Some(target), true, false);
            return Err(err("revoked"));
        }
        let permit = state
            .sync
            .engine
            .sync_permit()
            .map_err(|_| err("unavailable"))?;
        let tr = state
            .sync
            .current_transport()
            .ok_or_else(|| err("unavailable"))?;
        let result = permit
            .run(tr.send_private_text(target, || async {
                let _policy = this.lock_policy().await;
                if peer(&state.store, target, true).await.is_none() {
                    this.notify_revoked(&app, Some(target), true, false);
                    return None;
                }
                let inner = this.0.lock().ok()?;
                if inner.epoch != epoch
                    || !inner.draft.as_ref().is_some_and(|d| {
                        d.id == session_id && !d.revoked && d.sending && d.expires > Instant::now()
                    })
                {
                    return None;
                }
                #[cfg(windows)]
                {
                    let text =
                        orava_platform::read_private_clipboard(baseline, sequence, |source| {
                            app_allowed(&state.settings, source)
                        });
                    invalid_snapshot.store(text.is_none(), std::sync::atomic::Ordering::Relaxed);
                    text
                }
                #[cfg(not(windows))]
                {
                    let _ = (baseline, sequence);
                    None
                }
            }))
            .await
            .map_err(|_| err("unavailable"))?
            .map_err(|_| {
                err(
                    if invalid_snapshot.load(std::sync::atomic::Ordering::Relaxed) {
                        "clipboard_changed"
                    } else {
                        "rejected"
                    },
                )
            })?;
        Ok(PrivateSendDto { accepted: result })
    };
    let result = tokio::select! {
        biased;
        _ = cancelled.changed() => Err(err(if this.0.lock().is_ok_and(|inner| inner.draft.as_ref().is_some_and(|d| d.id == session_id && d.revoked)) { "revoked" } else { "expired" })),
        result = send_result => result,
    };
    let _ = end_session(&this, &session_id, false);
    result
}

#[tauri::command]
pub fn manual_sensitive_inbox(state: State<'_, AppState>) -> Vec<PrivateInboxDto> {
    if !enabled(&state.settings) {
        return Vec::new();
    }
    state
        .sync
        .private
        .0
        .lock()
        .ok()
        .map_or_else(Vec::new, |mut inner| {
            let now = Instant::now();
            inner.inbox.retain(|item| item.expires > now);
            inner
                .inbox
                .iter()
                .map(|item| PrivateInboxDto {
                    inbox_id: item.id.clone(),
                    sender_name: item.name.clone(),
                    expires_at_ms: expires_at(item.expires),
                })
                .collect()
        })
}

#[tauri::command]
pub fn manual_sensitive_discard(
    app: AppHandle,
    state: State<'_, AppState>,
    inbox_id: String,
) -> Result<(), IpcError> {
    {
        let mut inner = state
            .sync
            .private
            .0
            .lock()
            .map_err(|_| err("unavailable"))?;
        inner.inbox.retain(|item| item.id != inbox_id);
    }
    let _ = app.emit("manual_sensitive_changed", ());
    Ok(())
}

#[tauri::command]
pub async fn manual_sensitive_copy(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    inbox_id: String,
) -> Result<(), IpcError> {
    if !enabled(&state.settings) {
        return Err(err("unavailable"));
    }
    let (epoch, sender) = {
        let inner = state
            .sync
            .private
            .0
            .lock()
            .map_err(|_| err("unavailable"))?;
        let item = inner
            .inbox
            .iter()
            .find(|i| i.id == inbox_id && i.expires > Instant::now())
            .ok_or_else(|| err("expired"))?;
        (inner.epoch, item.sender)
    };
    let _policy = state.sync.private.lock_policy().await;
    peer(&state.store, sender, false)
        .await
        .ok_or_else(|| err("rejected"))?;
    let mut inner = state
        .sync
        .private
        .0
        .lock()
        .map_err(|_| err("unavailable"))?;
    if inner.epoch != epoch || inner.draft.is_some() || !enabled(&state.settings) {
        return Err(err("unavailable"));
    }
    let index = inner
        .inbox
        .iter()
        .position(|i| i.id == inbox_id && i.expires > Instant::now())
        .ok_or_else(|| err("expired"))?;
    let item = inner.inbox.remove(index).ok_or_else(|| err("expired"))?;
    let _ = app.emit("manual_sensitive_changed", ());
    #[cfg(windows)]
    {
        let hwnd = window.hwnd().map_err(|_| err("unavailable"))?;
        orava_platform::write_private_clipboard(hwnd.0 as isize, &item.text)
            .ok_or_else(|| err("unavailable"))
    }
    #[cfg(not(windows))]
    {
        let _ = (window, item);
        Err(err("unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_confirmation_is_bound_expiring_and_consumable_once() {
        let now = Instant::now();
        let mut draft = Draft {
            id: "session".to_owned(),
            target: DeviceIdentity::generate().device_id(),
            baseline: 21,
            confirmation: None,
            sending: false,
            revoked: false,
            expires: now + TTL,
        };
        assert_eq!(draft.consume("early", now), None);
        draft.confirmation = Some(("intended".into(), 22));
        assert_eq!(draft.consume("wrong", now), None);
        assert_eq!(draft.consume("intended", now + TTL), None);
        assert_eq!(draft.consume("intended", now), Some(22));
        assert_eq!(draft.consume("intended", now), None);
    }

    #[tokio::test]
    async fn private_policy_rejects_removed_and_wrong_direction_peers() {
        use orava_core::HlcClock;
        use orava_store::SyncMode;
        use orava_sync::{SyncConfig, SyncEngine};
        let local_dir = tempfile::tempdir().unwrap();
        let remote_dir = tempfile::tempdir().unwrap();
        let store = Store::open(local_dir.path()).unwrap();
        let remote_store = Store::open(remote_dir.path()).unwrap();
        let engine = SyncEngine::new(
            DeviceIdentity::generate(),
            "local",
            "test",
            store.clone(),
            Arc::new(Mutex::new(HlcClock::default())),
            SyncConfig::default(),
        );
        let remote = SyncEngine::new(
            DeviceIdentity::generate(),
            "remote",
            "test",
            remote_store,
            Arc::new(Mutex::new(HlcClock::default())),
            SyncConfig::default(),
        );
        let who = remote.local_id();
        assert!(peer(&store, who, true).await.is_none());
        engine
            .record_device_added(remote.local_device_info(), 100)
            .await
            .unwrap();
        assert!(peer(&store, who, true).await.is_some());
        store
            .set_device_sync_mode(who, SyncMode::Send)
            .await
            .unwrap();
        assert!(peer(&store, who, true).await.is_some());
        assert!(peer(&store, who, false).await.is_none());
        engine.record_device_removed(who, 200).await.unwrap();
        assert!(peer(&store, who, true).await.is_none());
        assert!(peer(&store, who, false).await.is_none());
    }
    #[test]
    fn permission_revocation_does_not_release_announced_capture_hold() {
        let state = PrivateTransfers::default();
        let peer = DeviceIdentity::generate().device_id();
        let expires = Instant::now() + TTL;
        state.0.lock().unwrap().draft = Some(Draft {
            id: "synthetic-draft".into(),
            target: peer,
            baseline: 17,
            confirmation: Some(("token".into(), 18)),
            sending: false,
            revoked: false,
            expires,
        });
        assert_eq!(
            state.revoke(None, true, true).0.as_deref(),
            Some("synthetic-draft")
        );
        let mut inner = state.0.lock().unwrap();
        let draft = inner
            .draft
            .as_mut()
            .expect("announced hold must stay registered");
        assert_eq!(draft.expires, expires);
        assert_eq!(draft.consume("token", Instant::now()), None);
    }

    #[test]
    fn unrelated_device_revocation_keeps_draft_and_inbox() {
        let state = PrivateTransfers::default();
        let target = DeviceIdentity::generate().device_id();
        let unrelated = DeviceIdentity::generate().device_id();
        let expires = Instant::now() + TTL;
        {
            let mut i = state.0.lock().unwrap();
            i.draft = Some(Draft {
                id: "draft".into(),
                target,
                baseline: 1,
                confirmation: Some(("synthetic-token".into(), 2)),
                sending: false,
                revoked: false,
                expires,
            });
            i.inbox.push_back(Inbox {
                id: "inbox".into(),
                sender: target,
                name: "fixture".into(),
                text: "synthetic-only".into(),
                expires,
            });
        }
        assert_eq!(state.revoke(Some(unrelated), true, true), (None, false));
        let mut i = state.0.lock().unwrap();
        assert_eq!(i.inbox.len(), 1);
        assert_eq!(
            i.draft
                .as_mut()
                .unwrap()
                .consume("synthetic-token", Instant::now()),
            Some(2)
        );
    }
}
