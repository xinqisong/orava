//! 基于 `PRAGMA user_version` 的顺序迁移器；已发布的迁移脚本不可修改。

use rusqlite::Connection;

use crate::error::StoreError;

const MIGRATIONS: &[(i32, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_local_kind.sql")),
    (3, include_str!("../migrations/0003_sensitive.sql")),
    (4, include_str!("../migrations/0004_backup_local.sql")),
    (5, include_str!("../migrations/0005_detach_clip_meta.sql")),
];

/// 按顺序应用所有尚未执行的迁移脚本。
pub fn run_migrations(conn: &mut Connection) -> Result<(), StoreError> {
    let current_version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    for &(version, sql) in MIGRATIONS {
        if version <= current_version {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "applied SQLite migration");
    }

    Ok(())
}
