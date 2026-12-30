//! Decompresses a fetched NAR as it streams and measures it, so the check against the signed
//! `NarHash` and `NarSize` needs no buffer: the decoder writes into a sink that hashes and counts
//! and refuses bytes beyond the announced size.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use async_compression::tokio::write::{BrotliDecoder, BzDecoder, XzDecoder, ZstdDecoder};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use speichr_protocol::{Compression, NarHash, Sha256Hash};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// The decompressed NAR is longer than the size the narinfo announces.
#[derive(Debug, thiserror::Error)]
#[error("the decompressed NAR exceeds the announced size")]
pub(crate) struct NarTooLong;

impl NarTooLong {
    pub(crate) fn caused(error: &io::Error) -> bool {
        error
            .get_ref()
            .is_some_and(|source| source.downcast_ref::<Self>().is_some())
    }
}

/// What the decompressed NAR turned out to be.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Measured {
    pub(crate) size: u64,
    pub(crate) hash: NarHash,
}

/// Counts and hashes what is written, and fails when more than `limit` bytes arrive.
struct Tally {
    sha: Sha256,
    size: u64,
    limit: u64,
}

impl AsyncWrite for Tally {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let total = self.size.saturating_add(buf.len() as u64);
        if total > self.limit {
            return Poll::Ready(Err(io::Error::other(NarTooLong)));
        }
        self.size = total;
        self.sha.update(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The most memory the xz decoder may use; a stream that asks for more is refused.
const XZ_MEMORY_LIMIT: u64 = 256 * 1024 * 1024;

enum NarDecoder {
    Plain(Tally),
    Zstd(ZstdDecoder<Tally>),
    Xz(XzDecoder<Tally>),
    Bzip2(BzDecoder<Tally>),
    Brotli(BrotliDecoder<Tally>),
}

impl NarDecoder {
    /// A decoder for `compression` that refuses a NAR longer than `limit` bytes.
    fn new(compression: Compression, limit: u64) -> Self {
        let tally = Tally {
            sha: Sha256::new(),
            size: 0,
            limit,
        };
        match compression {
            Compression::None => Self::Plain(tally),
            Compression::Zstd => Self::Zstd(ZstdDecoder::new(tally)),
            Compression::Xz => Self::Xz(XzDecoder::with_mem_limit(tally, XZ_MEMORY_LIMIT)),
            Compression::Bzip2 => Self::Bzip2(BzDecoder::new(tally)),
            Compression::Br => Self::Brotli(BrotliDecoder::new(tally)),
        }
    }

    async fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain(sink) => sink.write_all(chunk).await,
            Self::Zstd(decoder) => decoder.write_all(chunk).await,
            Self::Xz(decoder) => decoder.write_all(chunk).await,
            Self::Bzip2(decoder) => decoder.write_all(chunk).await,
            Self::Brotli(decoder) => decoder.write_all(chunk).await,
        }
    }

    /// Ends the stream (a truncated one fails) and returns what was measured.
    async fn finish(self) -> io::Result<Measured> {
        let tally = match self {
            Self::Plain(sink) => sink,
            Self::Zstd(mut decoder) => {
                decoder.shutdown().await?;
                decoder.into_inner()
            }
            Self::Xz(mut decoder) => {
                decoder.shutdown().await?;
                decoder.into_inner()
            }
            Self::Bzip2(mut decoder) => {
                decoder.shutdown().await?;
                decoder.into_inner()
            }
            Self::Brotli(mut decoder) => {
                decoder.shutdown().await?;
                decoder.into_inner()
            }
        };
        Ok(Measured {
            size: tally.size,
            hash: NarHash::new(Sha256Hash::from_bytes(tally.sha.finalize().into())),
        })
    }
}

type Step = (NarDecoder, io::Result<()>);

/// Decompresses and measures the file of a narinfo. Decompression and hashing cost CPU time
/// that must not stall the runtime, so each chunk runs on the blocking pool (the sink never
/// waits, so the async decoder runs to completion there). No thread is held between chunks: the
/// decoder moves into the task and back, one chunk at a time, in order. A chunk is decoded while
/// the caller writes and sends it; the next `feed` or `finish` waits for it, so an error shows up
/// one call later.
pub(crate) struct NarCheck {
    runtime: Handle,
    decoder: Option<NarDecoder>,
    running: Option<JoinHandle<Step>>,
}

impl NarCheck {
    /// Starts a check for `compression` that refuses a NAR longer than `limit` bytes.
    pub(crate) fn start(compression: Compression, limit: u64) -> Self {
        Self {
            runtime: Handle::current(),
            decoder: Some(NarDecoder::new(compression, limit)),
            running: None,
        }
    }

    /// Hands a chunk of the file to the check. An error is the one of an earlier chunk that ended
    /// the check.
    pub(crate) async fn feed(&mut self, chunk: Bytes) -> io::Result<()> {
        let mut decoder = self.settle().await?;
        let runtime = self.runtime.clone();
        self.running = Some(tokio::task::spawn_blocking(move || {
            let result = runtime.block_on(decoder.write(&chunk));
            (decoder, result)
        }));
        Ok(())
    }

    /// Ends the stream (a truncated one fails) and returns what was measured.
    pub(crate) async fn finish(mut self) -> io::Result<Measured> {
        let decoder = self.settle().await?;
        let runtime = self.runtime.clone();
        tokio::task::spawn_blocking(move || runtime.block_on(decoder.finish()))
            .await
            .map_err(|e| failed(&e))?
    }

    /// Waits for the chunk in progress and takes the decoder back.
    async fn settle(&mut self) -> io::Result<NarDecoder> {
        if let Some(running) = self.running.take() {
            let (decoder, result) = running.await.map_err(|e| failed(&e))?;
            result?;
            self.decoder = Some(decoder);
        }
        self.decoder
            .take()
            .ok_or_else(|| io::Error::other("the check of the NAR is over"))
    }
}

fn failed(error: &tokio::task::JoinError) -> io::Error {
    io::Error::other(format!("the check of the NAR failed: {error}"))
}

#[cfg(test)]
mod tests {
    use async_compression::tokio::write::{BrotliEncoder, BzEncoder, XzEncoder, ZstdEncoder};

    use super::*;

    /// The data compressed with `Encoder::new(Vec::new())`.
    macro_rules! compressed {
        ($encoder:ident, $data:expr) => {{
            let mut encoder = $encoder::new(Vec::new());
            encoder.write_all($data).await.unwrap();
            encoder.shutdown().await.unwrap();
            std::mem::take(encoder.get_mut())
        }};
    }

    async fn check(compression: Compression, file: &[u8], limit: u64) -> io::Result<Measured> {
        let mut check = NarCheck::start(compression, limit);
        for chunk in file.chunks(1000) {
            check.feed(Bytes::copy_from_slice(chunk)).await?;
        }
        check.finish().await
    }

    #[tokio::test]
    async fn every_compression_of_a_narinfo_is_decompressed_and_measured() {
        let nar: Vec<u8> = (0..20_000u32)
            .flat_map(|n| (n % 251).to_le_bytes())
            .collect();
        let expected = Sha256Hash::from_bytes(Sha256::digest(&nar).into());
        let files = [
            (Compression::None, nar.clone()),
            (Compression::Zstd, compressed!(ZstdEncoder, &nar)),
            (Compression::Xz, compressed!(XzEncoder, &nar)),
            (Compression::Bzip2, compressed!(BzEncoder, &nar)),
            (Compression::Br, compressed!(BrotliEncoder, &nar)),
        ];
        for (compression, file) in files {
            let measured = check(compression, &file, nar.len() as u64).await.unwrap();
            assert_eq!(measured.size, nar.len() as u64, "{compression}");
            assert_eq!(*measured.hash.sha256(), expected, "{compression}");
        }
    }

    #[tokio::test]
    async fn a_nar_longer_than_the_limit_is_refused() {
        let nar = vec![7u8; 5_000];
        let file = compressed!(ZstdEncoder, &nar);

        let error = check(Compression::Zstd, &file, 100).await.unwrap_err();

        assert!(NarTooLong::caused(&error), "{error}");
    }

    #[tokio::test]
    async fn a_file_of_several_compressed_streams_is_not_taken_for_the_whole_nar() {
        let nar = vec![7u8; 5_000];
        let files = [
            (
                Compression::Zstd,
                [
                    compressed!(ZstdEncoder, &nar),
                    compressed!(ZstdEncoder, &nar),
                ],
            ),
            (
                Compression::Xz,
                [compressed!(XzEncoder, &nar), compressed!(XzEncoder, &nar)],
            ),
            (
                Compression::Bzip2,
                [compressed!(BzEncoder, &nar), compressed!(BzEncoder, &nar)],
            ),
        ];
        for (compression, parts) in files {
            let file = parts.concat();

            let measured = check(compression, &file, 2 * nar.len() as u64).await;

            assert!(measured.is_err(), "{compression}");
        }
    }
}
