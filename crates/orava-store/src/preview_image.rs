//! Local-only image render authorization and bounded raster reads.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use orava_core::{ClipId, DEFAULT_MAX_CLIP_BYTES};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Store, StoreError, blobs, parse_hash, pool::ReadPool, spawn_read};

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
        self.read_preview_image_with_blob_transform(id, access, |bytes| bytes)
            .await
    }

    /// Apply an optional rendering transform to blob-backed raster data on the same bounded
    /// worker slot, outside the DB connection, then re-authorize the exact source before use.
    /// Small inline images are served as stored.
    pub async fn read_preview_image_with_blob_transform(
        &self,
        id: ClipId,
        access: ImagePreviewAccess,
        transform: impl FnOnce(Vec<u8>) -> Vec<u8> + Send + 'static,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        // Previously the SQLite pool also bounded concurrent image reads. Keep that
        // bound separately so browsing never ties up all database connections on I/O.
        let slot = self
            .inner
            .read_pool
            .image_preview_slots()
            .acquire_owned()
            .await
            .map_err(|err| StoreError::TaskJoin(err.to_string()))?;
        let pool = Arc::clone(&self.inner.read_pool);
        let blobs_dir = self.inner.blobs_dir.clone();
        spawn_read(move || {
            let _slot = slot;
            preview_image_map(
                &pool,
                id,
                access,
                |raw| read_blob_image(&blobs_dir, raw),
                transform,
            )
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

enum SelectedImage {
    Inline(Vec<u8>),
    Blob {
        mime: String,
        hash: Vec<u8>,
        size: i64,
    },
}

fn select_image(
    conn: &Connection,
    id: ClipId,
    access: ImagePreviewAccess,
) -> Result<Option<SelectedImage>, StoreError> {
    let (allow, require) = access.flags();
    let sql = format!(
        "SELECT f.inline, f.blob_hash, f.mime, f.size {SELECTABLE_IMAGE}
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
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        Some((Some(bytes), _, _, _)) => Some(SelectedImage::Inline(bytes)),
        Some((None, Some(hash), mime, size)) => Some(SelectedImage::Blob { mime, hash, size }),
        _ => None,
    })
}

#[cfg(test)]
fn preview_image(
    pool: &ReadPool,
    id: ClipId,
    access: ImagePreviewAccess,
    read_blob: impl FnOnce(&[u8]) -> Result<Vec<u8>, StoreError>,
) -> Result<Option<Vec<u8>>, StoreError> {
    preview_image_map(pool, id, access, read_blob, |bytes| bytes)
}

fn preview_image_map(
    pool: &ReadPool,
    id: ClipId,
    access: ImagePreviewAccess,
    read_blob: impl FnOnce(&[u8]) -> Result<Vec<u8>, StoreError>,
    transform: impl FnOnce(Vec<u8>) -> Vec<u8>,
) -> Result<Option<Vec<u8>>, StoreError> {
    let selected = pool.with_conn(|conn| match select_image(conn, id, access)? {
        Some(SelectedImage::Inline(bytes)) if can_read(conn, id, access)? => {
            Ok(Some(SelectedImage::Inline(bytes)))
        }
        Some(blob @ SelectedImage::Blob { .. }) => Ok(Some(blob)),
        _ => Ok(None),
    })?;

    let bytes = match selected {
        None => return Ok(None),
        Some(SelectedImage::Inline(bytes)) => bytes,
        Some(SelectedImage::Blob { mime, hash, size }) => {
            let source = read_blob(&hash)?;
            if source.is_empty() || source.len() as u64 > DEFAULT_MAX_CLIP_BYTES {
                return Ok(None);
            }
            let bytes = transform(source);
            // Authorize the exact blob that was read, not just any remaining image.
            // Another transaction can mark, remove, or replace the format during I/O.
            if !pool.with_conn(|conn| can_read_blob(conn, id, access, &mime, &hash, size))? {
                return Ok(None);
            }
            bytes
        }
    };
    Ok((!bytes.is_empty() && bytes.len() as u64 <= DEFAULT_MAX_CLIP_BYTES).then_some(bytes))
}

fn can_read_blob(
    conn: &Connection,
    id: ClipId,
    access: ImagePreviewAccess,
    mime: &str,
    hash: &[u8],
    size: i64,
) -> Result<bool, StoreError> {
    let (allow, require) = access.flags();
    let sql = format!(
        "SELECT EXISTS(SELECT 1 {SELECTABLE_IMAGE}
            AND f.mime = ?5 AND f.blob_hash = ?6 AND f.size = ?7 AND f.inline IS NULL)"
    );
    Ok(conn.query_row(
        &sql,
        params![
            id.as_bytes().as_slice(),
            allow,
            require,
            i64::try_from(DEFAULT_MAX_CLIP_BYTES).unwrap_or(i64::MAX),
            mime,
            hash,
            size
        ],
        |r| r.get(0),
    )?)
}

fn read_blob_image(blobs_dir: &Path, raw: &[u8]) -> Result<Vec<u8>, StoreError> {
    let file = File::open(blobs::blob_file_path(blobs_dir, &parse_hash(raw)?))?;
    let mut bytes = Vec::new();
    file.take(DEFAULT_MAX_CLIP_BYTES + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
#[path = "preview_image_tests.rs"]
mod tests;
