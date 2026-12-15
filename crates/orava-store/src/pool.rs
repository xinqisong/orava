//! 轻量级 SQLite 读连接池（默认 4 个 WAL 只读连接），零额外连接池依赖。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};

use rusqlite::{Connection, OpenFlags};
use tokio::sync::Semaphore;

use crate::error::StoreError;

pub const DEFAULT_READ_POOL_SIZE: usize = 4;

pub struct ReadPool {
    conns: Mutex<VecDeque<Connection>>,
    available: Condvar,
    image_preview_slots: Arc<Semaphore>,
}

impl ReadPool {
    /// 打开指定数量的 WAL 只读连接。
    pub fn open(db_path: &Path, size: usize) -> Result<Self, StoreError> {
        let count = size.max(1);
        let mut queue = VecDeque::with_capacity(count);
        for _ in 0..count {
            let conn = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.busy_timeout(std::time::Duration::from_millis(5_000))?;
            conn.execute_batch("PRAGMA query_only = ON; PRAGMA foreign_keys = ON;")?;
            crate::search_candidate::register(&conn)?;
            queue.push_back(conn);
        }
        Ok(Self {
            conns: Mutex::new(queue),
            available: Condvar::new(),
            image_preview_slots: Arc::new(Semaphore::new(count)),
        })
    }

    pub fn image_preview_slots(&self) -> Arc<Semaphore> {
        Arc::clone(&self.image_preview_slots)
    }

    /// 借用一个读连接执行同步闭包，返回后自动归还到池中。
    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let conn = self.checkout();
        let result = f(&conn);
        self.checkin(conn);
        result
    }

    fn checkout(&self) -> Connection {
        let mut guard = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(conn) = guard.pop_front() {
                return conn;
            }
            guard = self
                .available
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn checkin(&self, conn: Connection) {
        let mut guard = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push_back(conn);
        self.available.notify_one();
    }
}
