use axum::http::{HeaderMap, header};
use speichr_storage::ByteRange;

/// What the `Range` header asks for. Only one `bytes=<start>-[<end>]` range is served; the
/// rest (several ranges, a suffix range, other units, bad numbers) is answered with the
/// whole object, which HTTP allows for any range a server does not support. The server sends
/// no validator, so a request with `If-Range` cannot be matched and gets the whole object.
pub(crate) fn requested(headers: &HeaderMap) -> Option<ByteRange> {
    if headers.contains_key(header::IF_RANGE) {
        return None;
    }
    let spec = headers
        .get(header::RANGE)?
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: u64 = start.parse().ok()?;
    if end.is_empty() {
        return Some(ByteRange::From { start });
    }
    let last: u64 = end.parse().ok()?;
    if last < start {
        return None;
    }
    // The end of a ByteRange is exclusive. An end past u64::MAX cannot be expressed;
    // reading to the end of the object gives the same bytes
    Some(
        last.checked_add(1)
            .map_or(ByteRange::From { start }, |end| ByteRange::Bounded {
                start,
                end,
            }),
    )
}
