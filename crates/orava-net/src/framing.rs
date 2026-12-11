//! QUIC 流长度前缀分帧工具（4 字节大端长度 + `postcard` 载荷），限制单帧大小防 OOM。

use iroh::endpoint::{RecvStream, SendStream};
use orava_sync::TransportError;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// 同步控制消息单帧上限（4 MiB，高于单批 1 MiB Ops 载荷并留出元数据余量）。
pub const MAX_CONTROL_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Blob 流单次传输上限（64 MiB）。
pub const MAX_BLOB_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub async fn write_frame<T: Serialize>(
    send: &mut SendStream,
    value: &T,
    max_bytes: usize,
) -> Result<(), TransportError> {
    let payload = postcard::to_allocvec(value).map_err(|e| TransportError::Codec(e.to_string()))?;
    write_raw_frame(send, &payload, max_bytes).await
}

pub async fn read_frame<T: DeserializeOwned>(
    recv: &mut RecvStream,
    max_bytes: usize,
) -> Result<Option<T>, TransportError> {
    let Some(bytes) = read_raw_frame(recv, max_bytes).await? else {
        return Ok(None);
    };
    let decoded = postcard::from_bytes(&bytes).map_err(|e| TransportError::Codec(e.to_string()))?;
    Ok(Some(decoded))
}

pub async fn write_raw_frame(
    send: &mut SendStream,
    bytes: &[u8],
    max_bytes: usize,
) -> Result<(), TransportError> {
    if bytes.len() > max_bytes {
        return Err(TransportError::Codec(format!(
            "frame size {} exceeds limit {}",
            bytes.len(),
            max_bytes
        )));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| TransportError::Codec("frame length overflow".to_owned()))?;
    send.write_all(&len.to_be_bytes())
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    send.write_all(bytes)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    Ok(())
}

pub async fn read_raw_frame(
    recv: &mut RecvStream,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, TransportError> {
    let mut len_buf = [0u8; 4];
    match recv.read_exact(&mut len_buf).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(TransportError::Io(e.to_string())),
    }

    let len = usize::try_from(u32::from_be_bytes(len_buf))
        .map_err(|_| TransportError::Codec("invalid frame length".to_owned()))?;
    if len > max_bytes {
        return Err(TransportError::Codec(format!(
            "incoming frame size {len} exceeds limit {max_bytes}"
        )));
    }

    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    Ok(Some(payload))
}
