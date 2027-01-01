//! Hex/base64 codecs, OS CSPRNG, constant-time equality, and encoding Scheme primitives.

use super::*;

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes_to_hex(bytes)
}

pub fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    hex_to_bytes(hex)
}

pub fn base64_encode(data: &[u8], url_safe: bool, pad: bool) -> String {
    base64_encode_impl(data, url_safe, pad)
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    base64_decode_impl(input)
}

pub(super) fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0F) as usize]);
    }
    String::from_utf8(out).unwrap_or_default()
}

pub(super) fn hex_to_bytes(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        out.push((nibble(chunk[0])? << 4) | nibble(chunk[1])?);
    }
    Some(out)
}

fn base64_encode_impl(data: &[u8], url_safe: bool, pad: bool) -> String {
    let table: &[u8] = if url_safe {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(table[((n >> 18) & 0x3F) as usize] as char);
        out.push(table[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(table[((n >> 6) & 0x3F) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(table[(n & 0x3F) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn base64_decode_impl(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\n' | b'\r' | b'\t'))
        .collect();
    let val = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let trimmed = bytes.as_slice();
    let trimmed = trimmed
        .strip_suffix(b"==")
        .or_else(|| trimmed.strip_suffix(b"="))
        .unwrap_or(trimmed);
    if trimmed.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut i = 0;
    while i < trimmed.len() {
        let rem = trimmed.len() - i;
        let a = val(trimmed[i])? as u32;
        let b = val(trimmed[i + 1])? as u32;
        if rem >= 4 {
            let c = val(trimmed[i + 2])? as u32;
            let d = val(trimmed[i + 3])? as u32;
            let n = (a << 18) | (b << 12) | (c << 6) | d;
            out.push((n >> 16) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
            out.push((n & 0xFF) as u8);
            i += 4;
        } else if rem == 3 {
            let c = val(trimmed[i + 2])? as u32;
            let n = (a << 18) | (b << 12) | (c << 6);
            out.push((n >> 16) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
            i += 3;
        } else {
            let n = (a << 18) | (b << 12);
            out.push((n >> 16) as u8);
            i += 2;
        }
    }
    Some(out)
}

pub(super) fn fill_os_random(buf: &mut [u8]) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let mut f = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
        f.read_exact(buf)
            .map_err(|e| format!("failed to read OS randomness: {e}"))
    }
    #[cfg(windows)]
    {
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        #[link(name = "bcrypt")]
        unsafe extern "system" {
            fn BCryptGenRandom(
                h_algorithm: *mut std::ffi::c_void,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            // SAFETY: Passes a valid writable slice pointer and length to Windows BCryptGenRandom.
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status != 0 {
                return Err(format!(
                    "BCryptGenRandom failed with NTSTATUS 0x{status:08x}"
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buf;
        Err("OS CSPRNG unsupported on this target".to_string())
    }
}

pub(super) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(super) fn install_encodings_and_utils(vm: &mut VM) {
    vm.register_native(
        "base64-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "base64-encode")?;
            let s = base64_encode_impl(&data, false, true);
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );
    vm.register_native(
        "base64-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "base64-decode")?;
            let bytes = base64_decode_impl(&s)
                .ok_or_else(|| vm.runtime_error("base64-decode: invalid base64 input"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    vm.register_native(
        "base64url-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "base64url-encode")?;
            let s = base64_encode_impl(&data, true, false);
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );
    vm.register_native(
        "base64url-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "base64url-decode")?;
            let bytes = base64_decode_impl(&s)
                .ok_or_else(|| vm.runtime_error("base64url-decode: invalid base64url input"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    vm.register_native(
        "hex-encode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let data = extract_bytes(args[0], vm, "hex-encode")?;
            let s = bytes_to_hex(&data);
            vm.alloc_with_gc(|h| h.make_string(s.clone()))
        },
    );
    vm.register_native(
        "hex-decode",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let s = vm.expect_string(args[0], "hex-decode")?;
            let bytes = hex_to_bytes(&s)
                .ok_or_else(|| vm.runtime_error("hex-decode: invalid hex string"))?;
            vm.alloc_with_gc(|h| h.make_bytevector(bytes.clone()))
        },
    );
    vm.register_native(
        "constant-time-equal?",
        NativeArity::Exact(2),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let a = extract_bytes(args[0], vm, "constant-time-equal?")?;
            let b = extract_bytes(args[1], vm, "constant-time-equal?")?;
            Ok(Value::from_bool(ct_eq(&a, &b)))
        },
    );
    vm.register_native(
        "crypto-random-bytes",
        NativeArity::Exact(1),
        ControlPrimitiveKind::None,
        None,
        |vm, args| {
            let Some(count) = vm.heap.int_value(args[0]) else {
                return Err(SchemeError::type_err(
                    "integer in 0..1048576",
                    vm.type_name(args[0]),
                    Some("crypto-random-bytes"),
                    vm.current_span(),
                ));
            };
            if !(0..=1_048_576).contains(&count) {
                return Err(SchemeError::type_err(
                    "integer in 0..1048576",
                    vm.type_name(args[0]),
                    Some("crypto-random-bytes"),
                    vm.current_span(),
                ));
            }
            vm.reserve_memory_budget(32usize.saturating_add(count as usize), &[])?;
            let mut bytes = vec![0u8; count as usize];
            fill_os_random(&mut bytes)
                .map_err(|e| vm.runtime_error(format!("crypto-random-bytes: {e}")))?;
            vm.alloc_bytevector(bytes)
        },
    );
}
