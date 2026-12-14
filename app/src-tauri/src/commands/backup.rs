//! Manual encrypted data backup IPC. The private filesystem path is owned by the host.
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use orava_store::{BackupEntry, BackupScope, StoreError, backup_hash};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{Emitter, State, WebviewWindow};
use zeroize::{Zeroize, Zeroizing};

use crate::backup_crypto as crypto;
use crate::state::{AppState, current_unix_ms};

use crate::error::IpcError;

#[derive(Clone, Copy, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum BackupScopeDto {
    All,
    Pinned,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum BackupExportStatusDto {
    Saved,
    Cancelled,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BackupExportDto {
    pub status: BackupExportStatusDto,
    pub item_count: u32,
    pub excluded_count: u32,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BackupSelectionDto {
    pub token: String,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BackupPreviewDto {
    pub token: String,
    pub expires_at_ms: f64,
    pub scope: BackupScopeDto,
    pub item_count: u32,
    pub pinned_count: u32,
    pub duplicate_count: u32,
    pub would_import_count: u32,
    pub oldest_at_ms: Option<f64>,
    pub newest_at_ms: Option<f64>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BackupRestoreDto {
    pub imported_count: u32,
    pub duplicate_count: u32,
}

const TTL: Duration = Duration::from_secs(120);
const EXPIRED: &str = "backup_preview_expired";
const BUSY: &str = "backup_busy";
const PASSWORD: &str = "backup_invalid_password";

/// One settings-owned slot. The selected file is immutable in memory; an
/// authenticated preview never reopens the filesystem path at commit.
#[derive(Clone, Default)]
pub(crate) struct BackupBroker {
    state: Arc<Mutex<BrokerState>>,
    job: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct BrokerState {
    generation: u64,
    pending: Option<Lease>,
}

struct Lease {
    token: String,
    expires: Instant,
    value: BackupStage,
}

enum BackupStage {
    Selected(Arc<Vec<u8>>),
    Reviewed(SecretEntries),
}

struct SecretEntries(Vec<BackupEntry>);

impl Drop for SecretEntries {
    fn drop(&mut self) {
        for entry in &mut self.0 {
            entry.data.zeroize();
        }
    }
}

impl BackupBroker {
    fn state(&self) -> MutexGuard<'_, BrokerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn clear(&self) {
        let mut state = self.state();
        state.generation = state.generation.wrapping_add(1);
        state.pending = None;
    }

    fn start_selection(&self) -> u64 {
        let mut state = self.state();
        state.generation = state.generation.wrapping_add(1);
        state.pending = None;
        state.generation
    }

    fn selected(&self, token: &str) -> Result<(u64, Arc<Vec<u8>>), IpcError> {
        let mut guard = self.state();
        if guard
            .pending
            .as_ref()
            .is_some_and(|lease| lease.expires <= Instant::now())
        {
            guard.pending = None;
        }
        match &guard.pending {
            Some(Lease {
                token: existing,
                value: BackupStage::Selected(data),
                ..
            }) if existing == token => Ok((guard.generation, Arc::clone(data))),
            _ => Err(error(EXPIRED)),
        }
    }

    fn put_selected(&self, generation: u64, data: Vec<u8>) -> Result<String, IpcError> {
        let token = crypto::random_token().map_err(error)?;
        {
            let mut state = self.state();
            if state.generation != generation {
                return Err(error(EXPIRED));
            }
            state.pending = Some(Lease {
                token: token.clone(),
                expires: Instant::now() + TTL,
                value: BackupStage::Selected(Arc::new(data)),
            });
        }
        self.expire_later(token.clone());
        Ok(token)
    }

    fn put_preview(
        &self,
        generation: u64,
        prior: &str,
        entries: SecretEntries,
    ) -> Result<String, IpcError> {
        let token = crypto::random_token().map_err(error)?;
        {
            let mut state = self.state();
            let current = state.generation == generation
                && state.pending.as_ref().is_some_and(|lease| {
                    lease.token == prior
                        && lease.expires > Instant::now()
                        && matches!(lease.value, BackupStage::Selected(_))
                });
            if !current {
                return Err(error(EXPIRED));
            }
            state.pending = Some(Lease {
                token: token.clone(),
                expires: Instant::now() + TTL,
                value: BackupStage::Reviewed(entries),
            });
        }
        self.expire_later(token.clone());
        Ok(token)
    }

    fn expire_later(&self, token: String) {
        let broker = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(TTL).await;
            broker.cancel_if(&token);
        });
    }

    fn cancel_if(&self, token: &str) {
        let mut state = self.state();
        if state
            .pending
            .as_ref()
            .is_some_and(|lease| lease.token == token)
        {
            state.generation = state.generation.wrapping_add(1);
            state.pending = None;
        }
    }

    fn take_preview(&self, token: &str) -> Result<SecretEntries, IpcError> {
        let mut state = self.state();
        let valid = state.pending.as_ref().is_some_and(|lease| {
            lease.token == token
                && lease.expires > Instant::now()
                && matches!(lease.value, BackupStage::Reviewed(_))
        });
        if !valid {
            return Err(error(EXPIRED));
        }
        match state.pending.take().map(|lease| lease.value) {
            Some(BackupStage::Reviewed(data)) => Ok(data),
            _ => Err(error(EXPIRED)),
        }
    }
}

impl From<BackupScopeDto> for BackupScope {
    fn from(value: BackupScopeDto) -> Self {
        match value {
            BackupScopeDto::All => Self::All,
            BackupScopeDto::Pinned => Self::Pinned,
        }
    }
}

impl From<BackupScope> for BackupScopeDto {
    fn from(value: BackupScope) -> Self {
        match value {
            BackupScope::All => Self::All,
            BackupScope::Pinned => Self::Pinned,
        }
    }
}

fn error(code: &'static str) -> IpcError {
    IpcError::Platform(code.to_owned())
}

fn store_error(e: StoreError) -> IpcError {
    match e {
        StoreError::BackupTooLarge => error(crypto::TOO_LARGE),
        StoreError::BackupInvalid => error(crypto::INVALID),
        _ => error(crypto::IO),
    }
}

fn settings_window(window: &WebviewWindow) -> Result<(), IpcError> {
    if window.label() == "settings" && cfg!(target_os = "windows") {
        Ok(())
    } else {
        Err(error(crypto::UNSUPPORTED))
    }
}

fn owner(window: &WebviewWindow) -> Result<isize, IpcError> {
    settings_window(window)?;
    #[cfg(target_os = "windows")]
    {
        window
            .hwnd()
            .map(|hwnd| hwnd.0 as isize)
            .map_err(|_| error(crypto::IO))
    }
    #[cfg(not(target_os = "windows"))]
    Err(error(crypto::UNSUPPORTED))
}

fn check_password(password: &str, export: bool) -> Result<(), IpcError> {
    if password.is_empty()
        || password.len() > 256
        || (export && (password.chars().count() < 12 || password.trim().is_empty()))
    {
        Err(error(PASSWORD))
    } else {
        Ok(())
    }
}

async fn choose_path(
    window: &WebviewWindow,
    save: bool,
) -> Result<Option<std::path::PathBuf>, IpcError> {
    let owner = owner(window)?;
    tokio::task::spawn_blocking(move || orava_platform::pick_backup_path(owner, save))
        .await
        .map_err(|_| error(crypto::IO))?
        .map_err(|_| error(crypto::IO))
}

#[tauri::command]
pub async fn backup_export(
    window: WebviewWindow,
    state: State<'_, AppState>,
    broker: State<'_, BackupBroker>,
    scope: BackupScopeDto,
    password: String,
) -> Result<BackupExportDto, IpcError> {
    let password = Zeroizing::new(password);
    settings_window(&window)?;
    check_password(&password, true)?;
    let _job = broker.job.try_lock().map_err(|_| error(BUSY))?;
    let Some(path) = choose_path(&window, true).await? else {
        return Ok(BackupExportDto {
            status: BackupExportStatusDto::Cancelled,
            item_count: 0,
            excluded_count: 0,
        });
    };
    let scoped = scope.into();
    let ignored_apps = state
        .settings
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ignored_apps
        .clone();
    let snapshot = state
        .store
        .backup_snapshot_excluding_apps(scoped, ignored_apps)
        .await
        .map_err(store_error)?;
    let entries = SecretEntries(snapshot.entries);
    let item_count = entries.0.len() as u32;
    tokio::task::spawn_blocking(move || {
        crypto::write_new(&path, scoped, &entries.0, password.as_bytes())
    })
    .await
    .map_err(|_| error(crypto::IO))?
    .map_err(error)?;
    Ok(BackupExportDto {
        status: BackupExportStatusDto::Saved,
        item_count,
        excluded_count: snapshot.excluded,
    })
}

#[tauri::command]
pub async fn backup_choose_restore(
    window: WebviewWindow,
    broker: State<'_, BackupBroker>,
) -> Result<Option<BackupSelectionDto>, IpcError> {
    settings_window(&window)?;
    let _job = broker.job.try_lock().map_err(|_| error(BUSY))?;
    let generation = broker.start_selection();
    let Some(path) = choose_path(&window, false).await? else {
        return Ok(None);
    };
    let data = tokio::task::spawn_blocking(move || crypto::read_snapshot(&path))
        .await
        .map_err(|_| error(crypto::IO))?
        .map_err(error)?;
    Ok(Some(BackupSelectionDto {
        token: broker.put_selected(generation, data)?,
    }))
}

#[tauri::command]
pub async fn backup_preview(
    window: WebviewWindow,
    state: State<'_, AppState>,
    broker: State<'_, BackupBroker>,
    selection_token: String,
    password: String,
) -> Result<BackupPreviewDto, IpcError> {
    let password = Zeroizing::new(password);
    settings_window(&window)?;
    check_password(&password, false)?;
    let _job = broker.job.try_lock().map_err(|_| error(BUSY))?;
    let (generation, encrypted) = broker.selected(&selection_token)?;
    let (scope, entries, hashes) = tokio::task::spawn_blocking(move || {
        let (scope, entries) = crypto::open(&encrypted, password.as_bytes()).map_err(error)?;
        let entries = SecretEntries(entries);
        let hashes = entries
            .0
            .iter()
            .map(backup_hash)
            .collect::<Result<Vec<_>, _>>()
            .map_err(store_error)?;
        Ok::<_, IpcError>((scope, entries, hashes))
    })
    .await
    .map_err(|_| error(crypto::IO))??;
    let counts = state
        .store
        .backup_preview_counts(hashes)
        .await
        .map_err(store_error)?;
    let item_count = entries.0.len() as u32;
    let pinned_count = entries.0.iter().filter(|e| e.pinned).count() as u32;
    let oldest_at_ms = entries
        .0
        .iter()
        .map(|e| e.captured_ms)
        .min()
        .map(|ms| ms as f64);
    let newest_at_ms = entries
        .0
        .iter()
        .map(|e| e.captured_ms)
        .max()
        .map(|ms| ms as f64);
    let token = broker.put_preview(generation, &selection_token, entries)?;
    Ok(BackupPreviewDto {
        token,
        expires_at_ms: current_unix_ms().saturating_add(TTL.as_millis() as u64) as f64,
        scope: scope.into(),
        item_count,
        pinned_count,
        oldest_at_ms,
        newest_at_ms,
        duplicate_count: counts.duplicates,
        would_import_count: counts.proposed,
    })
}

#[tauri::command]
pub async fn backup_restore(
    window: WebviewWindow,
    state: State<'_, AppState>,
    broker: State<'_, BackupBroker>,
    token: String,
) -> Result<BackupRestoreDto, IpcError> {
    settings_window(&window)?;
    let _job = broker.job.try_lock().map_err(|_| error(BUSY))?;
    let mut entries = broker.take_preview(&token)?;
    let stats = state
        .store
        .backup_restore(std::mem::take(&mut entries.0), state.sync.engine.local_id())
        .await
        .map_err(store_error)?;
    if stats.proposed > 0 {
        let _ = window.emit("clips_restored", ());
    }
    Ok(BackupRestoreDto {
        imported_count: stats.proposed,
        duplicate_count: stats.duplicates,
    })
}

#[tauri::command]
pub async fn backup_cancel(
    window: WebviewWindow,
    broker: State<'_, BackupBroker>,
    token: String,
) -> Result<(), IpcError> {
    settings_window(&window)?;
    broker.cancel_if(&token);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn native_selection_snapshot_cannot_be_reused_after_review_cancel_or_commit() {
        let broker = BackupBroker::default();
        let stale = broker.start_selection();
        broker.clear();
        assert!(broker.put_selected(stale, b"synthetic".to_vec()).is_err());

        let generation = broker.start_selection();
        let selection = broker
            .put_selected(generation, b"fixture envelope".to_vec())
            .unwrap();
        assert!(broker.take_preview(&selection).is_err());
        let (active, encrypted) = broker.selected(&selection).unwrap();
        assert_eq!(active, generation);
        assert_eq!(encrypted.as_slice(), b"fixture envelope");
        let preview = broker
            .put_preview(active, &selection, SecretEntries(vec![]))
            .unwrap();
        assert_ne!(selection, preview);
        assert!(broker.selected(&selection).is_err());
        assert!(broker.take_preview(&preview).is_ok());
        assert!(broker.take_preview(&preview).is_err());

        let new = broker.start_selection();
        let token = broker.put_selected(new, b"new fixture".to_vec()).unwrap();
        broker.cancel_if(&preview);
        assert!(broker.selected(&token).is_ok());
        broker.cancel_if(&token);
        assert!(broker.selected(&token).is_err());

        let gen2 = broker.start_selection();
        let old = broker
            .put_selected(gen2, b"fixture expired".to_vec())
            .unwrap();
        broker.state().pending.as_mut().unwrap().expires = Instant::now();
        assert!(broker.selected(&old).is_err());
    }

    #[tokio::test]
    async fn real_authenticated_archive_flows_from_immutable_selection_to_local_import() {
        let dir = tempfile::tempdir().unwrap();
        let key = b"synthetic test password";
        let source_id = orava_core::DeviceId::from_bytes([9; 32]);
        let file = dir.path().join("roundtrip.oravabackup");
        let original = BackupEntry {
            captured_ms: 1000,
            pinned: true,
            format: orava_store::BackupFormat::Text,
            data: b"synthetic clipboard fixture".to_vec(),
        };
        crypto::write_new(&file, BackupScope::Pinned, &[original], key).unwrap();
        let selected = crypto::read_snapshot(&file).unwrap();
        let broker = BackupBroker::default();
        let generation = broker.start_selection();
        let selection = broker.put_selected(generation, selected).unwrap();
        // Verification uses the originally selected bytes, even after the file changes.
        std::fs::write(&file, b"replacement after choosing").unwrap();
        let (generation, immutable) = broker.selected(&selection).unwrap();
        let (_, entries) = crypto::open(&immutable, key).ok().unwrap();
        let target = orava_store::Store::open(&dir.path().join("isolated-store")).unwrap();
        assert_eq!(target.count().await.unwrap(), 0);
        let hashes = entries
            .iter()
            .map(backup_hash)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            target.backup_preview_counts(hashes).await.unwrap().proposed,
            1
        );
        assert_eq!(target.count().await.unwrap(), 0);
        let token = broker
            .put_preview(generation, &selection, SecretEntries(entries))
            .unwrap();
        let mut accepted = broker.take_preview(&token).unwrap();
        let outcome = target
            .backup_restore(std::mem::take(&mut accepted.0), source_id)
            .await
            .unwrap();
        assert_eq!(outcome.proposed, 1);
        assert!(broker.take_preview(&token).is_err());
        assert!(target.version_vector().await.unwrap().is_empty());
        let snapshot = target.backup_snapshot(BackupScope::Pinned).await.unwrap();
        assert_eq!(snapshot.entries[0].data, b"synthetic clipboard fixture");
    }

    #[test]
    fn export_validates_password_without_trimming_real_spaces() {
        assert!(check_password("  synthetic fixture  ", true).is_ok());
        assert!(check_password("short", true).is_err());
        assert!(check_password(&" ".repeat(18), true).is_err());
        assert!(check_password(&"☃".repeat(86), true).is_err());
        assert!(check_password("  synthetic fixture  ", false).is_ok());
    }
}
