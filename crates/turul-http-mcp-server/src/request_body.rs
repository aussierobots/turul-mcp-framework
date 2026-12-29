//! Reading a request body without buffering more than the configured limit.

use bytes::Bytes;
use http_body::Body;
use http_body_util::{BodyExt, LengthLimitError, Limited};

/// Why a request body was not read.
#[derive(Debug)]
pub(crate) enum ReadBodyError {
    /// The body is longer than the limit; reading stopped there.
    TooLarge,
    /// The connection or the body stream failed.
    Failed(Box<dyn std::error::Error + Send + Sync>),
}

/// Reads `body` to its end, stopping as soon as it exceeds `limit` bytes.
pub(crate) async fn read_body<B>(body: B, limit: usize) -> Result<Bytes, ReadBodyError>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) if err.is::<LengthLimitError>() => Err(ReadBodyError::TooLarge),
        Err(err) => Err(ReadBodyError::Failed(err)),
    }
}
