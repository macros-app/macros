//! Zero-dependency RFC 4648 base64 encoder and decoder (for OSC 52 clipboard and
//! Kitty Graphics Protocol payloads).

const ENCODE_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `input` as standard RFC 4648 base64 with `=` padding.
pub fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(ENCODE_TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(ENCODE_TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(ENCODE_TABLE[(n & 0x3F) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(ENCODE_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(ENCODE_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(ENCODE_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(ENCODE_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(ENCODE_TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[inline]
fn decode_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes standard (or URL-safe) base64, ignoring ASCII whitespace and accepting
/// both padded and unpadded inputs. Returns `None` on invalid characters.
pub fn decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut saw_pad = false;

    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            saw_pad = true;
            continue;
        }
        if saw_pad {
            return None;
        }
        buf[count] = decode_val(b)?;
        count += 1;
        if count == 4 {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            out.push((buf[1] << 4) | (buf[2] >> 2));
            out.push((buf[2] << 6) | buf[3]);
            count = 0;
        }
    }

    match count {
        0 => Some(out),
        2 => {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            Some(out)
        }
        3 => {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            out.push((buf[1] << 4) | (buf[2] >> 2));
            Some(out)
        }
        _ => None,
    }
}
