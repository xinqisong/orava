//! 存储层错误定义（不包含任何剪贴板原文内容）。

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("clip not found")]
    NotFound,
    #[error("sensitive preview unavailable")]
    SensitiveUnavailable,
    #[error("backup content invalid")]
    BackupInvalid,
    #[error("backup exceeds supported limits")]
    BackupTooLarge,
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupted database record: {0}")]
    Corrupted(String),
    #[error("failed to encode local operation")]
    EncodeOp,
    #[error("store writer thread closed")]
    WriterClosed,
    #[error("blocking task failed: {0}")]
    TaskJoin(String),
}
