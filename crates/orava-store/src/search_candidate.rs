//! 搜索候选的廉价字节过滤；真正的匹配仍由 SQL LIKE 保持兼容。
use std::convert::Infallible;

use rusqlite::functions::FunctionFlags;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Result};

pub(super) fn register(conn: &Connection) -> Result<()> {
    conn.create_scalar_function(
        "orava_search_candidate",
        5,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| {
            let needle =
                ctx.get_or_create_aux(4, |value| Ok::<_, Infallible>(Needle::new(text(value))))?;
            Ok(needle.contains_in(text(ctx.get_raw(0)))
                || needle.contains_in(text(ctx.get_raw(1)))
                || needle.contains_in(text(ctx.get_raw(2)))
                || needle.contains_in(text(ctx.get_raw(3))))
        },
    )
}

fn text(value: ValueRef<'_>) -> &[u8] {
    match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes,
        _ => &[],
    }
}

struct Needle {
    bytes: Vec<u8>,
    shifts: [usize; 256],
}
impl Needle {
    fn new(bytes: &[u8]) -> Self {
        let bytes = bytes.to_ascii_lowercase();
        let mut shifts = [bytes.len(); 256];
        let prefix = bytes.len().saturating_sub(1);
        for (i, &b) in bytes[..prefix].iter().enumerate() {
            shifts[usize::from(b)] = prefix - i;
        }
        Self { bytes, shifts }
    }

    fn contains_in(&self, haystack: &[u8]) -> bool {
        let Some((&tail, head)) = self.bytes.split_last() else {
            return true;
        };
        // SQLite LIKE 把嵌入的 NUL 当作字符串终结符；保持原查询，不做候选排除。
        if self.bytes.contains(&0) {
            return true;
        }
        // contains 在 Rust 标准库内可按机器字宽加速，先排除少量关键字节。
        let has_byte = |byte: u8| {
            haystack.contains(&byte)
                || (byte.is_ascii_lowercase() && haystack.contains(&byte.to_ascii_uppercase()))
        };
        if !has_byte(tail) {
            return false;
        }
        if head.is_empty() {
            return true;
        }
        if !has_byte(head[0]) || (head.len() > 2 && !has_byte(head[head.len() / 2])) {
            return false;
        }
        let mut end = head.len();
        while let Some(&last) = haystack.get(end) {
            let last = last.to_ascii_lowercase();
            if last == tail && haystack[end - head.len()..end].eq_ignore_ascii_case(head) {
                return true;
            }
            // Horspool 跳步保证至少 1，略过已知不可能匹配的尾字节。
            end += self.shifts[usize::from(last)];
        }
        false
    }
}
