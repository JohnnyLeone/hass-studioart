//! Base64: standard with padding (RFC 4648 §4) for WebSocket keys and
//! FLAC headers, URL-safe without padding (§5) for Sendspin ids and Noise
//! messages.

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        let chars = chunk.len() + 1;
        for i in 0..4 {
            if i < chars {
                out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

fn decode(text: &str, alphabet: &[u8; 64]) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for byte in text.bytes() {
        let value = alphabet.iter().position(|&c| c == byte)? as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    // Leftover bits must be zero padding, and a single leftover character
    // can't occur in valid input.
    if bits >= 6 || acc & ((1 << bits) - 1) != 0 {
        return None;
    }
    Some(out)
}

/// Standard alphabet with `=` padding.
pub fn encode_standard(data: &[u8]) -> String {
    encode(data, STANDARD, true)
}

pub fn decode_standard(text: &str) -> Option<Vec<u8>> {
    decode(text, STANDARD)
}

/// URL-safe alphabet without padding.
pub fn encode_url(data: &[u8]) -> String {
    encode(data, URL, false)
}

pub fn decode_url(text: &str) -> Option<Vec<u8>> {
    if text.contains('=') {
        return None;
    }
    decode(text, URL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, coded) in cases {
            assert_eq!(encode_standard(plain.as_bytes()), coded);
            assert_eq!(decode_standard(coded).unwrap(), plain.as_bytes());
        }
    }

    #[test]
    fn url_safe_without_padding() {
        let data = [0xfb, 0xff, 0xbf, 0x01];
        assert_eq!(encode_url(&data), "-_-_AQ");
        assert_eq!(decode_url("-_-_AQ").unwrap(), data);
        assert!(decode_url("-_-_AQ==").is_none());
        assert!(decode_url("abc$").is_none());
        // The spec's Sentinel psk_id.
        let id = decode_url("GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo").unwrap();
        assert_eq!(id.len(), 32);
        assert_eq!(&id[..4], &[0x18, 0x5b, 0x15, 0xf6]);
    }

    #[test]
    fn non_zero_trailing_bits_are_rejected() {
        assert!(decode_standard("Zh==").is_none());
        assert!(decode_standard("Z").is_none());
    }
}
