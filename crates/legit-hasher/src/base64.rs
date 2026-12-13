//! Standard base64, RFC 4648 section 4, decoded by hand: the one alphabet, `=` padding optional.

/// Decode standard base64. Padding is optional; whitespace and the URL-safe alphabet are refused.
pub(crate) fn decode(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    let unpadded = match bytes {
        [rest @ .., b'=', b'='] | [rest @ .., b'='] => {
            if !bytes.len().is_multiple_of(4) {
                return Err("is padded but isn't a multiple of 4 characters long".to_owned());
            }
            rest
        }
        _ => bytes,
    };
    if unpadded.len() % 4 == 1 {
        return Err("has a length no base64 can have".to_owned());
    }
    let mut out = Vec::with_capacity(unpadded.len() / 4 * 3 + 2);
    for (index, chunk) in unpadded.chunks(4).enumerate() {
        let mut quad = [0u32; 4];
        for (offset, &byte) in chunk.iter().enumerate() {
            quad[offset] = u32::from(value(byte).ok_or_else(|| {
                format!(
                    "holds `{}` at character {}, which isn't standard base64",
                    char::from(byte).escape_default(),
                    index * 4 + offset
                )
            })?);
        }
        let joined = quad[0] << 18 | quad[1] << 12 | quad[2] << 6 | quad[3];
        let three = joined.to_be_bytes();
        out.extend_from_slice(&three[1..chunk.len()]);
    }
    Ok(out)
}

/// How many bytes `text` decodes to, read from its length and its padding alone: exactly what
/// [`decode`] returns when the text is valid, so a limit can be held before decoding anything.
pub(crate) fn decoded_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let padding = bytes.iter().rev().take(2).take_while(|&&byte| byte == b'=').count();
    let unpadded = bytes.len() - padding;
    unpadded / 4 * 3
        + match unpadded % 4 {
            2 => 1,
            3 => 2,
            _ => 0,
        }
}

/// The 6-bit value of a base64 character.
const fn value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, decoded_len};

    #[test]
    fn the_rfc_vectors_decode_padded_or_not() {
        for (encoded, plain) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
            ("Zg", "f"),
            ("Zm9vYmE", "fooba"),
        ] {
            assert_eq!(decode(encoded).as_deref(), Ok(plain.as_bytes()), "{encoded}");
        }
        assert_eq!(decode("//+/").as_deref(), Ok(&[0xFF, 0xFF, 0xBF][..]));
    }

    #[test]
    fn the_decoded_length_is_exact_padded_or_not() {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for length in 0..64 {
            // Every byte value somewhere, so no length is right by accident of the content...
            let plain: Vec<u8> = (0..length).map(|at| (at * 37 + 11) as u8).collect();
            let mut padded = String::new();
            for chunk in plain.chunks(3) {
                let mut three = [0u8; 3];
                three[..chunk.len()].copy_from_slice(chunk);
                let joined = u32::from(three[0]) << 16 | u32::from(three[1]) << 8 | u32::from(three[2]);
                for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                    padded.push(if index <= chunk.len() {
                        char::from(ALPHABET[(joined >> shift & 63) as usize])
                    } else {
                        '='
                    });
                }
            }
            let unpadded = padded.trim_end_matches('=');
            for text in [padded.as_str(), unpadded] {
                assert_eq!(decode(text).as_deref(), Ok(&plain[..]), "{text}");
                assert_eq!(decoded_len(text), length, "{text}");
            }
        }
        // At the decoder's limit, whose length isn't a multiple of 3: padded text of exactly the
        // limit is within it, and one byte more is over...
        let limit = legit_hashes::DECODE_MAX_INPUT;
        let padded = |bytes: usize| bytes.div_ceil(3) * 4;
        let unpadded = |bytes: usize| bytes / 3 * 4 + [0, 2, 3][bytes % 3];
        for length in [padded(limit), unpadded(limit)] {
            let text = "A".repeat(length);
            let text = if length == padded(limit) && !limit.is_multiple_of(3) {
                format!("{}{}", &text[..length - (3 - limit % 3)], "=".repeat(3 - limit % 3))
            } else {
                text
            };
            assert_eq!(decoded_len(&text), limit);
        }
        assert_eq!(decoded_len(&"A".repeat(unpadded(limit + 1))), limit + 1);
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in ["Z", "Zm9=v", "Zm9 v", "Zm-_", "Zg=", "Zm9vY"] {
            assert!(decode(bad).is_err(), "{bad}");
        }
    }
}
