//! Local-only image render authorization and bounded raster reads.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use orava_core::{ClipId, DEFAULT_MAX_CLIP_BYTES};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Store, StoreError, blobs, parse_hash, spawn_read};

#[derive(Clone, Copy)]
pub enum ImagePreviewAccess {
    /// Ordinary image cards, including sensitive ones only after a local opt-in.
    Card { show_sensitive: bool },
    /// An explicitly revealed image must still be marked.
    Reveal,
}

impl ImagePreviewAccess {
    fn flags(self) -> (bool, bool) {
        match self {
            Self::Card { show_sensitive } => (show_sensitive, false),
            Self::Reveal => (true, true),
        }
    }
}

const SELECTABLE_IMAGE: &str = "
    FROM classified_clips c INNER JOIN clip_formats f ON f.clip_id = c.id
    WHERE c.id = ?1 AND c.kind = 'image'
      AND (?2 OR c.sensitive = 0) AND (NOT ?3 OR c.sensitive = 1)
      AND lower(trim(f.mime)) IN ('image/png','image/jpeg','image/gif','image/webp','image/bmp')
      AND f.size BETWEEN 1 AND ?4
      AND NOT EXISTS (SELECT 1 FROM clip_meta m WHERE m.clip_id = c.id
                      AND m.field = 'deleted' AND m.value = X'01')";

impl Store {
    /// Does not load any bytes. Used before issuing a reveal or after a disk read.
    pub async fn can_preview_image(
        &self,
        id: ClipId,
        access: ImagePreviewAccess,
    ) -> Result<bool, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        spawn_read(move || pool.with_conn(|conn| can_read(conn, id, access))).await
    }

    /// Reads a single allowed raster format, inline or blob-backed, without exposing its path.
    /// Sync continues to read its blobs through the separate sync/storage API.
    pub async fn read_preview_image(
        &self,
        id: ClipId,
        access: ImagePreviewAccess,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            pool.with_conn(|conn| {
                let data = read_image(conn, &blobs_dir, id, access)?;
                if can_read(conn, id, access)? {
                    Ok(data)
                } else {
                    Ok(None)
                }
            })
        })
        .await
    }
}

fn can_read(conn: &Connection, id: ClipId, access: ImagePreviewAccess) -> Result<bool, StoreError> {
    let (allow, require) = access.flags();
    let sql = format!("SELECT EXISTS(SELECT 1 {SELECTABLE_IMAGE})");
    Ok(conn.query_row(
        &sql,
        params![
            id.as_bytes().as_slice(),
            allow,
            require,
            i64::try_from(DEFAULT_MAX_CLIP_BYTES).unwrap_or(i64::MAX)
        ],
        |r| r.get(0),
    )?)
}

fn read_image(
    conn: &Connection,
    blobs_dir: &Path,
    id: ClipId,
    access: ImagePreviewAccess,
) -> Result<Option<Vec<u8>>, StoreError> {
    let (allow, require) = access.flags();
    let sql = format!(
        "SELECT f.inline, f.blob_hash {SELECTABLE_IMAGE}
           ORDER BY CASE lower(trim(f.mime)) WHEN 'image/png' THEN 0 WHEN 'image/jpeg' THEN 1 ELSE 2 END,
                    f.mime LIMIT 1"
    );
    let row = conn
        .query_row(
            &sql,
            params![
                id.as_bytes().as_slice(),
                allow,
                require,
                i64::try_from(DEFAULT_MAX_CLIP_BYTES).unwrap_or(i64::MAX)
            ],
            |r| {
                Ok((
                    r.get::<_, Option<Vec<u8>>>(0)?,
                    r.get::<_, Option<Vec<u8>>>(1)?,
                ))
            },
        )
        .optional()?;
    let bytes = match row {
        Some((Some(bytes), _)) => bytes,
        Some((None, Some(raw))) => {
            let file = File::open(blobs::blob_file_path(blobs_dir, &parse_hash(&raw)?))?;
            let mut bytes = Vec::new();
            file.take(DEFAULT_MAX_CLIP_BYTES + 1)
                .read_to_end(&mut bytes)?;
            bytes
        }
        _ => return Ok(None),
    };
    Ok((!bytes.is_empty() && bytes.len() as u64 <= DEFAULT_MAX_CLIP_BYTES).then_some(bytes))
}
