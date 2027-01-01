use std::collections::HashMap;
use std::io::Read;

use crate::frontend::{SchemeError, SchemeResult};
use crate::runtime::VM;
use crate::value::heap_objects::{ControlPrimitiveKind, HashMapObject, HeapObject, NativeArity};
use crate::value::{BigInt, Value};

mod aead;
mod ed25519;
mod encoding;
mod sha2;

pub use aead::{aes_gcm_open, aes_gcm_seal, chacha20_poly1305_open, chacha20_poly1305_seal};
pub use ed25519::{ed25519_public_key, ed25519_sign, ed25519_verify};
pub use encoding::{base64_decode, base64_encode, hex_decode, hex_encode};
pub use sha2::{hmac_sha256, sha256, sha384, sha512};

use aead::install_aead;
use ed25519::install_ed25519;
use encoding::{bytes_to_hex, ct_eq, fill_os_random, hex_to_bytes, install_encodings_and_utils};
use sha2::install_hashing_and_hmac;

pub fn install(vm: &mut VM) {
    install_encodings_and_utils(vm);
    install_hashing_and_hmac(vm);
    install_aead(vm);
    install_ed25519(vm);
}

pub(super) fn extract_bytes(value: Value, vm: &VM, context: &str) -> SchemeResult<Vec<u8>> {
    if let Some(bv) = vm.heap.as_bytevector(value) {
        return Ok(bv.clone());
    }
    if let Some(s) = vm.heap.as_string(value) {
        return Ok(s.as_bytes().to_vec());
    }
    Err(SchemeError::type_err(
        "string or bytevector",
        vm.type_name(value),
        Some(context),
        vm.current_span(),
    ))
}
