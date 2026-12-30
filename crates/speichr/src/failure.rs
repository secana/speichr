use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use tracing::error;

/// Why a request of the cache is not answered with the object.
#[derive(Debug)]
pub(crate) enum Failure {
    BadRequest(String),
    /// The body of the request broke off while it was read
    BrokenBody(String),
    NotFound,
    /// A read without a valid read token: the `Authorization` header is not one, or it is
    /// missing where anonymous reads are refused
    Unauthorized,
    /// The body stopped for longer than `upload.idle_timeout_seconds`; the device may try again
    RequestTimeout(String),
    /// The device sends more than the server allows
    TooLarge(String),
    /// The request is valid but the state of the server does not allow it
    Conflict(String),
    /// The body does not match what the device announced
    Unprocessable(String),
    /// The size of the object, for `Content-Range: bytes */<size>`
    RangeNotSatisfiable(u64),
    /// The NAR could not be fetched from the upstream
    BadGateway,
    Internal,
}

impl Failure {
    /// Logs the error with what the server was doing; the client only learns that it failed.
    pub(crate) fn internal(error: &dyn std::error::Error) -> Self {
        error!(%error, "cannot answer the request");
        Self::Internal
    }
}

impl<E: std::error::Error> From<E> for Failure {
    fn from(error: E) -> Self {
        Self::internal(&error)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::BadRequest(reason) | Self::BrokenBody(reason) => {
                (StatusCode::BAD_REQUEST, reason).into_response()
            }
            Self::RequestTimeout(reason) => (StatusCode::REQUEST_TIMEOUT, reason).into_response(),
            Self::NotFound => StatusCode::NOT_FOUND.into_response(),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Basic realm=\"speichr\"")],
                "unauthorized: a valid read token is required",
            )
                .into_response(),
            Self::TooLarge(reason) => (StatusCode::PAYLOAD_TOO_LARGE, reason).into_response(),
            Self::Conflict(reason) => (StatusCode::CONFLICT, reason).into_response(),
            Self::Unprocessable(reason) => {
                (StatusCode::UNPROCESSABLE_ENTITY, reason).into_response()
            }
            Self::RangeNotSatisfiable(size) => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response(),
            Self::BadGateway => StatusCode::BAD_GATEWAY.into_response(),
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
}
