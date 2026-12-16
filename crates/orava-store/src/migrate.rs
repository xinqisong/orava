//! 基于 `PRAGMA user_version` 的顺序迁移器；已发布的迁移脚本不可修改。

use rusqlite::Connection;

use crate::error::StoreError;

const MIGRATIONS: &[(i32, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_local_kind.sql")),
    (3, include_str!("../migrations/0003_sensitive.sql")),
    (4, include_str!("../migrations/0004_backup_local.sql")),
    (5, include_str!("../migrations/0005_detach_clip_meta.sql")),
    (6, include_str!("../migrations/0006_sync_endpoints.sql")),
];

/// 按顺序应用所有尚未执行的迁移脚本。
pub fn run_migrations(conn: &mut Connection) -> Result<(), StoreError> {
    let current_version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    for &(version, sql) in MIGRATIONS {
        if version <= current_version {
            continue;
        }
        let tx = conn.transaction()?;
        if version == 6 && devices_has_endpoint_columns(&tx)? {
            // 列已存在（如测试回拨 user_version 重跑早期修复迁移），跳过重复 ADD COLUMN
        } else {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(version, "applied SQLite migration");
    }

    Ok(())
}

fn devices_has_endpoint_columns(conn: &Connection) -> Result<bool, StoreError> {
    let mut stmt = conn.prepare("PRAGMA table_info(devices)")?;
    let mut has_last_direct = false;
    let mut has_last_relay = false;
    let mut has_manual_direct = false;
    let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for col in cols {
        match col?.as_str() {
            "last_direct_addrs" => has_last_direct = true,
            "last_relay_url" => has_last_relay = true,
            "manual_direct_addrs" => has_manual_direct = true,
            _ => {}
        }
    }
    Ok(has_last_direct && has_last_relay && has_manual_direct)
}
