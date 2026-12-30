//! The two cookies of the login, built and read by hand: the attributes are fixed and a cookie
//! crate would add a dependency for a dozen lines.

use axum::http::{HeaderMap, HeaderValue, header};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Attributes<'a> {
    pub path: &'a str,
    pub secure: bool,
}

/// The value of the cookie `name` of the request, if it sent one.
pub(super) fn read<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
        .filter(|value| !value.is_empty())
}

/// A `Set-Cookie` value that lives `max_age_seconds`: `HttpOnly` and `SameSite=Lax`, so the cookie
/// comes along when the provider sends the browser back, but not with a cross-site request.
pub(super) fn set(
    name: &str,
    value: &str,
    attributes: Attributes<'_>,
    max_age_seconds: i64,
) -> HeaderValue {
    let secure = if attributes.secure { "; Secure" } else { "" };
    let text = format!(
        "{name}={value}; Max-Age={max_age_seconds}; Path={}; HttpOnly; SameSite=Lax{secure}",
        attributes.path
    );
    HeaderValue::from_str(&text)
        .expect("the name, the path and a base64url value are visible ASCII, valid in a header")
}

pub(super) fn clear(name: &str, attributes: Attributes<'_>) -> HeaderValue {
    set(name, "", attributes, 0)
}
