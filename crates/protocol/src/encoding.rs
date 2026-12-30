use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use zeroize::Zeroizing;

/// Decodes standard base64 into exactly `N` bytes. The reason names no part
/// of the input, so it is safe for secrets. Every buffer that holds decoded
/// bytes is owned here and wiped when dropped, also on the error paths: the
/// library decodes into it and allocates nothing of its own.
pub(crate) fn decode_base64_array<const N: usize>(
    input: &str,
) -> Result<Zeroizing<[u8; N]>, String> {
    let mut buffer = Zeroizing::new(vec![0u8; base64::decoded_len_estimate(input.len())]);
    let len = STANDARD
        .decode_slice(input, &mut buffer)
        .map_err(|_| "not valid base64".to_owned())?;
    if len != N {
        return Err(format!("decodes to {len} bytes, expected {N}"));
    }
    let mut array = Zeroizing::new([0u8; N]);
    array.copy_from_slice(&buffer[..N]);
    Ok(array)
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Length of the padded base64 of `byte_len` bytes.
pub(crate) const fn base64_len(byte_len: usize) -> usize {
    base64::encoded_len(byte_len, true).expect("a key or hash is far below usize::MAX")
}

/// Appends the base64 of secret `bytes` to `out`. The text is encoded into a
/// buffer owned here and wiped when dropped, not into the library's own
/// buffer, which would keep a copy.
pub(crate) fn encode_secret_base64_into(bytes: &[u8], out: &mut String) {
    let mut encoded = Zeroizing::new(vec![0u8; base64_len(bytes.len())]);
    let len = STANDARD
        .encode_slice(bytes, &mut encoded)
        .expect("the buffer holds the padded base64 of the input");
    out.push_str(std::str::from_utf8(&encoded[..len]).expect("base64 output is ASCII"));
}
