//! Coalesces small stream chunks into larger ones.
//!
//! S3 backends return network-sized chunks that vary wildly (36 bytes to
//! 192 KiB with HTTP/1 chunked encoding). Each chunk flowing through the HTTP
//! response body adds per-chunk overhead in hyper/axum. This adapter
//! accumulates small chunks until a target size is reached, reducing the
//! chunk count without adding latency (large chunks pass through immediately).

use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use futures::stream::BoxStream;

use crate::error::StorageError;

/// The target chunk size for coalesced reads: 256 KiB.
pub(crate) const TARGET_CHUNK_SIZE: usize = 256 * 1024;

/// State for the coalescing unfold.
struct CoalesceState {
    stream: BoxStream<'static, Result<Bytes, StorageError>>,
    buffer: BytesMut,
    /// A large chunk received while the buffer was non-empty, waiting to be
    /// yielded after the buffer is flushed.
    pending: Option<Bytes>,
    target_size: usize,
    done: bool,
}

/// Coalesces a stream of bytes chunks into larger chunks of approximately
/// `target_size` bytes.
///
/// Chunks larger than `target_size` pass through unchanged (after flushing
/// any pending buffer). Smaller chunks are accumulated until the target is
/// reached, then yielded as one chunk. The final partial chunk is yielded at
/// end of stream.
pub(crate) fn coalesce(
    stream: BoxStream<'static, Result<Bytes, StorageError>>,
    target_size: usize,
) -> BoxStream<'static, Result<Bytes, StorageError>> {
    let state = CoalesceState {
        stream,
        buffer: BytesMut::with_capacity(target_size),
        pending: None,
        target_size,
        done: false,
    };
    futures::stream::unfold(state, |mut state| async move {
        if state.done {
            return None;
        }
        loop {
            // Yield a pending large chunk first
            if let Some(chunk) = state.pending.take() {
                return Some((Ok(chunk), state));
            }
            match state.stream.next().await {
                None => {
                    state.done = true;
                    if state.buffer.is_empty() {
                        return None;
                    }
                    let chunk = Bytes::from(std::mem::replace(
                        &mut state.buffer,
                        BytesMut::with_capacity(state.target_size),
                    ));
                    return Some((Ok(chunk), state));
                }
                Some(Err(e)) => {
                    state.done = true;
                    return Some((Err(e), state));
                }
                Some(Ok(chunk)) => {
                    if chunk.len() >= state.target_size {
                        if state.buffer.is_empty() {
                            // Large chunk, empty buffer: pass through directly
                            return Some((Ok(chunk), state));
                        }
                        // Large chunk with pending buffer: flush buffer now,
                        // yield the large chunk on the next poll
                        let flushed = Bytes::from(std::mem::replace(
                            &mut state.buffer,
                            BytesMut::with_capacity(state.target_size),
                        ));
                        state.pending = Some(chunk);
                        return Some((Ok(flushed), state));
                    }
                    state.buffer.extend_from_slice(&chunk);
                    if state.buffer.len() >= state.target_size {
                        let merged = Bytes::from(std::mem::replace(
                            &mut state.buffer,
                            BytesMut::with_capacity(state.target_size),
                        ));
                        return Some((Ok(merged), state));
                    }
                    // Continue accumulating
                }
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use futures::stream;

    use super::*;

    #[allow(clippy::unnecessary_wraps)]
    fn ok_chunk(data: &[u8]) -> Result<Bytes, StorageError> {
        Ok(Bytes::copy_from_slice(data))
    }

    async fn collect(stream: BoxStream<'static, Result<Bytes, StorageError>>) -> Vec<Bytes> {
        stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(|r| r.expect("chunk"))
            .collect()
    }

    #[tokio::test]
    async fn small_chunks_are_merged_to_target() {
        // 64 KiB chunks divide evenly into 256 KiB
        let data = vec![0u8; 64 * 1024];
        let chunks: Vec<_> = (0..16).map(|_| ok_chunk(&data)).collect();
        let stream = stream::iter(chunks).boxed();
        let result = collect(coalesce(stream, 256 * 1024)).await;
        // 16 * 64 KiB = 1024 KiB -> 4 full 256 KiB chunks
        assert_eq!(result.len(), 4);
        for chunk in &result {
            assert_eq!(chunk.len(), 256 * 1024);
        }
    }

    #[tokio::test]
    async fn chunks_exceeding_target_are_yielded_as_is() {
        // 100 KiB chunks: 100+100=200 < 256, +100=300 >= 256 -> yields 300 KiB
        let data = vec![0u8; 100 * 1024];
        let chunks: Vec<_> = (0..3).map(|_| ok_chunk(&data)).collect();
        let stream = stream::iter(chunks).boxed();
        let result = collect(coalesce(stream, 256 * 1024)).await;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].len(), 300 * 1024);
    }

    #[tokio::test]
    async fn large_chunks_pass_through() {
        let big = vec![0u8; 512 * 1024];
        let chunks = vec![ok_chunk(&big), ok_chunk(&big)];
        let stream = stream::iter(chunks).boxed();
        let result = collect(coalesce(stream, 256 * 1024)).await;
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].len(), 512 * 1024);
        assert_eq!(result[1].len(), 512 * 1024);
    }

    #[tokio::test]
    async fn large_chunk_after_small_flushes_buffer_first() {
        let small_data = vec![0u8; 100 * 1024];
        let big_data = vec![1u8; 512 * 1024];
        let chunks = vec![ok_chunk(&small_data), ok_chunk(&big_data)];
        let stream = stream::iter(chunks).boxed();
        let result = collect(coalesce(stream, 256 * 1024)).await;
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].len(), 100 * 1024);
        assert_eq!(result[1].len(), 512 * 1024);
        assert_eq!(result[1][0], 1);
    }

    #[tokio::test]
    async fn empty_stream_yields_nothing() {
        let stream = stream::iter(Vec::<Result<Bytes, StorageError>>::new()).boxed();
        let result = collect(coalesce(stream, 256 * 1024)).await;
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn error_is_propagated() {
        // On error the stream ends; any pending buffer is discarded since
        // the consumer will abort the response anyway.
        let chunks = vec![
            ok_chunk(&[0u8; 100]),
            Err(StorageError::NotFound {
                key: crate::key::ObjectKey::new("test").unwrap(),
            }),
        ];
        let stream = stream::iter(chunks).boxed();
        let results: Vec<_> = coalesce(stream, 256 * 1024).collect().await;
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
    }

    #[tokio::test]
    async fn tiny_chunks_are_merged() {
        // Simulate HTTP/1 chunked encoding: many tiny chunks
        let chunks: Vec<_> = (0..1000).map(|_| ok_chunk(&[0u8; 36])).collect();
        let stream = stream::iter(chunks).boxed();
        let result = collect(coalesce(stream, 256 * 1024)).await;
        // 1000 * 36 = 36000 bytes -> 1 partial chunk
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].len(), 36000);
    }
}
