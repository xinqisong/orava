//! Bounded binary schema for the encrypted backup payload, not the outer crypto envelope.
use zeroize::Zeroize;

use orava_store::{
    BACKUP_MAX_DATA_BYTES, BACKUP_MAX_FORMAT_BYTES, BACKUP_MAX_ITEMS, BackupEntry, BackupFormat,
    BackupScope, valid_format,
};

pub(crate) const MAX_PAYLOAD_BYTES: usize = BACKUP_MAX_DATA_BYTES + BACKUP_MAX_ITEMS * 14 + 5;

pub(crate) fn encode_payload(scope: BackupScope, entries: &[BackupEntry]) -> Option<Vec<u8>> {
    if entries.len() > BACKUP_MAX_ITEMS {
        return None;
    }
    let size = entries.iter().try_fold(5, |sum: usize, e| {
        sum.checked_add(14)?.checked_add(e.data.len())
    })?;
    if size > MAX_PAYLOAD_BYTES {
        return None;
    }
    let mut payload = Vec::with_capacity(size);
    payload.push(match scope {
        BackupScope::All => 0,
        BackupScope::Pinned => 1,
    });
    payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        payload.extend_from_slice(&entry.captured_ms.to_le_bytes());
        payload.push(u8::from(entry.pinned));
        payload.push(match entry.format {
            BackupFormat::Text => 0,
            BackupFormat::Png => 1,
        });
        payload.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        payload.extend_from_slice(&entry.data);
    }
    Some(payload)
}

/// Parse strict lengths only after authenticating the entire envelope.
pub(crate) fn decode_payload(mut payload: &[u8]) -> Option<(BackupScope, Vec<BackupEntry>)> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    let [scope] = take::<1>(&mut payload)?;
    let scope = match scope {
        0 => BackupScope::All,
        1 => BackupScope::Pinned,
        _ => return None,
    };
    let count = u32::from_le_bytes(take(&mut payload)?) as usize;
    if count > BACKUP_MAX_ITEMS || payload.len() < count * 14 {
        return None;
    }
    struct Pending(Vec<BackupEntry>);
    impl Drop for Pending {
        fn drop(&mut self) {
            for entry in &mut self.0 {
                entry.data.zeroize();
            }
        }
    }
    let mut entries = Pending(Vec::with_capacity(count));
    let mut data_total = 0_usize;
    for _ in 0..count {
        let captured_ms = u64::from_le_bytes(take(&mut payload)?);
        let [pin] = take::<1>(&mut payload)?;
        let pinned = match pin {
            0 => false,
            1 => true,
            _ => return None,
        };
        if scope == BackupScope::Pinned && !pinned {
            return None;
        }
        let [format] = take::<1>(&mut payload)?;
        let format = match format {
            0 => BackupFormat::Text,
            1 => BackupFormat::Png,
            _ => return None,
        };
        let size = u32::from_le_bytes(take(&mut payload)?) as usize;
        data_total = data_total.checked_add(size)?;
        if size > BACKUP_MAX_FORMAT_BYTES || data_total > BACKUP_MAX_DATA_BYTES {
            return None;
        }
        let (raw, rest) = payload.split_at_checked(size)?;
        if !valid_format(format, raw) {
            return None;
        }
        entries.0.push(BackupEntry {
            captured_ms,
            pinned,
            format,
            data: raw.to_vec(),
        });
        payload = rest;
    }
    payload
        .is_empty()
        .then(|| (scope, std::mem::take(&mut entries.0)))
}

fn take<const N: usize>(payload: &mut &[u8]) -> Option<[u8; N]> {
    let (prefix, rest) = payload.split_first_chunk::<N>()?;
    *payload = rest;
    Some(*prefix)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rejects_trailing_truncated_oversize_noncanonical_or_scope_inconsistent_payload() {
        let entry = BackupEntry {
            captured_ms: 1000,
            pinned: true,
            format: BackupFormat::Text,
            data: b"fixture".to_vec(),
        };
        let payload = encode_payload(BackupScope::Pinned, &[entry]).unwrap();
        assert!(decode_payload(&payload).is_some());
        for i in 0..payload.len() {
            assert!(decode_payload(&payload[..i]).is_none());
        }
        let mut larger = payload.clone();
        larger.extend_from_slice(b"junk");
        assert!(decode_payload(&larger).is_none());
        let mut malformed = payload.clone();
        malformed[13] = 0;
        assert!(decode_payload(&malformed).is_none());
        malformed[13] = 1;
        malformed[15..19].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_payload(&malformed).is_none());
        let mut count = payload;
        count[1..5].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_payload(&count).is_none());
    }
}
