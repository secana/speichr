use crate::Error;

const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
const WHAT: &str = "Nix base32";

/// Nix's base32: its own alphabet and its own (reversed) bit order.
pub struct Nix32;

impl Nix32 {
    pub const fn encoded_len(byte_len: usize) -> usize {
        if byte_len == 0 {
            0
        } else {
            (byte_len * 8 - 1) / 5 + 1
        }
    }

    pub fn encode(bytes: &[u8]) -> String {
        let len = Self::encoded_len(bytes.len());
        let mut out = String::with_capacity(len);
        for n in (0..len).rev() {
            let bit = n * 5;
            let (index, shift) = (bit / 8, bit % 8);
            let next = bytes.get(index + 1).copied().unwrap_or(0);
            let window = u16::from_le_bytes([bytes[index], next]) >> shift;
            out.push(char::from(ALPHABET[usize::from(window & 0x1f)]));
        }
        out
    }

    /// Decodes a string of `len * 5 / 8` bytes. Strings with set bits beyond
    /// the last byte are rejected, so every value has one encoding.
    pub fn decode(input: &str) -> Result<Vec<u8>, Error> {
        let size = input.len() * 5 / 8;
        let mut out = vec![0u8; size];
        for (n, c) in input.bytes().rev().enumerate() {
            let digit = digit_value(c).ok_or_else(|| {
                Error::new(
                    WHAT,
                    input,
                    format!("character {:?} is not allowed", char::from(c)),
                )
            })?;
            let bit = n * 5;
            let spread = u16::from(digit) << (bit % 8);
            let [low, high] = spread.to_le_bytes();
            for (index, byte) in [(bit / 8, low), (bit / 8 + 1, high)] {
                match out.get_mut(index) {
                    Some(slot) => *slot |= byte,
                    None if byte != 0 => {
                        return Err(Error::new(WHAT, input, "bits are set beyond the last byte"));
                    }
                    None => {}
                }
            }
        }
        Ok(out)
    }

    pub fn decode_array<const N: usize>(input: &str) -> Result<[u8; N], Error> {
        let expected = Self::encoded_len(N);
        if input.len() != expected {
            return Err(Error::new(
                WHAT,
                input,
                format!(
                    "length is {}, expected {expected} for {N} bytes",
                    input.len()
                ),
            ));
        }
        Self::decode(input)?
            .try_into()
            .map_err(|_| Error::new(WHAT, input, "decoded to an unexpected size"))
    }
}

fn digit_value(c: u8) -> Option<u8> {
    ALPHABET
        .iter()
        .position(|&a| a == c)
        .and_then(|position| u8::try_from(position).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_SHA256: [u8; 32] = [
        0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f, 0xb9,
        0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b, 0x78, 0x52,
        0xb8, 0x55,
    ];

    #[test]
    fn encodes_and_decodes_known_values() {
        let cases: [(&str, &[u8], &str); 4] = [
            ("empty", &[], ""),
            ("zero byte", &[0], "00"),
            ("full byte", &[0xff], "7z"),
            (
                "sha256 of the empty string",
                &EMPTY_SHA256,
                "0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73",
            ),
        ];
        for (name, bytes, text) in cases {
            assert_eq!(Nix32::encode(bytes), text, "encode {name}");
            assert_eq!(Nix32::decode(text).unwrap(), bytes, "decode {name}");
        }
    }

    #[test]
    fn the_hash_part_of_a_real_store_path_round_trips_to_20_bytes() {
        let text = "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g";
        let bytes: [u8; 20] = Nix32::decode_array(text).unwrap();
        assert_eq!(Nix32::encode(&bytes), text);
    }

    #[test]
    fn rejects_invalid_input_and_names_it() {
        let cases = [
            ("bad character", "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0e"),
            ("upper case", "04JSQP9QA8LNKYAA89D3BQBG3GZXHK0G"),
            ("too short", "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0"),
            ("too long", "04jsqp9qa8lnkyaa89d3bqbg3gzxhk0g0"),
        ];
        for (name, input) in cases {
            let err = Nix32::decode_array::<20>(input).unwrap_err();
            assert!(err.to_string().contains(input), "{name}: {err}");
        }
    }

    #[test]
    fn rejects_bits_beyond_the_last_byte() {
        // 52 digits carry 260 bits for 32 bytes: the top digit may use 4 bits.
        let input = format!("z{}", "0".repeat(51));
        assert!(Nix32::decode_array::<32>(&input).is_err());
    }
}
