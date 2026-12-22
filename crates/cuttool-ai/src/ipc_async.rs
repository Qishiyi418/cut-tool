//! Async length-prefixed JSON framing matching `cuttool_common::ipc` (`[u32 LE len][UTF-8 JSON]`).

use std::io;

use cuttool_common::ipc::{decode_frame_payload, encode_frame, IpcError, MAX_IPC_FRAME_BYTES};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const ERROR_BROKEN_PIPE: i32 = 109;
const ERROR_NO_DATA: i32 = 232;

/// Encodes and writes one length-prefixed JSON frame asynchronously, then flushes the stream.
pub async fn write_async_frame<W, T>(writer: &mut W, msg: &T) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_frame(msg)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one length-prefixed JSON frame asynchronously.
///
/// Returns `Ok(None)` when the peer closes the pipe cleanly before the first byte of a frame.
pub async fn read_async_frame_opt<R, T>(reader: &mut R) -> Result<Option<T>, IpcError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;

    while read_so_far < 4 {
        match reader.read(&mut len_buf[read_so_far..]).await {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(IpcError::UnexpectedEof);
            }
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if read_so_far == 0 && is_clean_pipe_close(&err) => return Ok(None),
            Err(err) => return Err(IpcError::Io(err)),
        }
    }

    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > MAX_IPC_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len,
            max: MAX_IPC_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    if let Err(err) = reader.read_exact(&mut payload).await {
        if err.kind() == io::ErrorKind::UnexpectedEof || is_clean_pipe_close(&err) {
            return Err(IpcError::UnexpectedEof);
        }
        return Err(IpcError::Io(err));
    }

    decode_frame_payload(&payload).map(Some)
}

fn is_clean_pipe_close(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::BrokenPipe
        || matches!(err.raw_os_error(), Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cuttool_common::ipc::{AiEvent, AiRequest, DownloadStatus};
    use cuttool_common::settings::TranslateEngine;

    #[tokio::test]
    async fn round_trips_async_frames_over_duplex_stream() {
        let (mut client, mut server) = tokio::io::duplex(4096);

        let req = AiRequest::TranslateStream {
            text: "Hello CutTool".to_string(),
            from: "en".to_string(),
            to: "zh-CN".to_string(),
            engine: TranslateEngine::CloudStream,
            provider_id: Some("qwen-mt".to_string()),
            lines_for_inplace: None,
            bypass_cache: false,
            override_provider: None,
        };
        let ev1 = AiEvent::TranslateDelta {
            delta: "你好".to_string(),
            accumulated: "你好".to_string(),
        };
        let ev2 = AiEvent::DownloadProgress {
            model_id: "ppocr-v5-mobile".to_string(),
            downloaded_bytes: 512,
            total_bytes: Some(1024),
            status: DownloadStatus::Downloading,
        };

        write_async_frame(&mut client, &req).await.unwrap();
        let decoded_req: AiRequest = read_async_frame_opt(&mut server).await.unwrap().unwrap();
        assert_eq!(decoded_req, req);

        write_async_frame(&mut server, &ev1).await.unwrap();
        write_async_frame(&mut server, &ev2).await.unwrap();
        drop(server);

        let got1: AiEvent = read_async_frame_opt(&mut client).await.unwrap().unwrap();
        let got2: AiEvent = read_async_frame_opt(&mut client).await.unwrap().unwrap();
        let eof: Option<AiEvent> = read_async_frame_opt(&mut client).await.unwrap();
        assert_eq!(got1, ev1);
        assert_eq!(got2, ev2);
        assert!(eof.is_none());
    }
}
