//! Reading a request body chunk by chunk, with a limit on the wait for the next chunk: a client
//! that stalls without disconnecting must not hold a task forever.

use std::time::Duration;

use axum::body::BodyDataStream;
use bytes::Bytes;
use futures::StreamExt;

/// Why the next chunk of a body did not arrive.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BodyError {
    /// No data came within the duration
    #[error("no data arrived for {0:?}")]
    Stalled(Duration),
    /// The body ended with an error, for example because the client disconnected
    #[error(transparent)]
    Broken(axum::Error),
}

/// The next chunk, or `None` at the end of the body.
pub(crate) async fn next_chunk(
    stream: &mut BodyDataStream,
    idle: Duration,
) -> Result<Option<Bytes>, BodyError> {
    match tokio::time::timeout(idle, stream.next()).await {
        Err(_) => Err(BodyError::Stalled(idle)),
        Ok(None) => Ok(None),
        Ok(Some(chunk)) => chunk.map(Some).map_err(BodyError::Broken),
    }
}
