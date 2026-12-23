use sha2::{Digest, Sha256};

const SALT: [u8; 16] = [
    0x7a, 0xc4, 0x1e, 0x93, 0x5b, 0x0f, 0xd8, 0x62, 0xa1, 0x3c, 0xe7, 0x49, 0x85, 0xb6, 0x2d, 0xcc,
];
const NONCE: [u8; 12] = [
    0x6f, 0x2a, 0x91, 0xd5, 0x48, 0xbc, 0x13, 0xe0, 0x77, 0x5c, 0xa4, 0x39,
];
const CIPHERTEXT: &[u8] = &[
    0xde, 0x19, 0x7e, 0x9e, 0x4c, 0xdb, 0x92, 0xa2, 0x5c, 0xbd, 0x65, 0xbb, 0x16, 0x4c, 0xda, 0x74,
    0xca, 0x31, 0x9b, 0x7e, 0x41, 0xf3, 0x4c, 0x73, 0xf8, 0x08, 0x22, 0x5e, 0x7b, 0xc2, 0x65, 0x03,
    0x0c, 0x53, 0x5b, 0xa3, 0x66, 0x5f, 0x10, 0x1a, 0x0f, 0x65, 0x4b, 0x5f, 0xec, 0x4c, 0x3c, 0x0e,
    0xfa, 0x34, 0x11, 0xb4, 0x2b, 0xe3, 0x39, 0x7d, 0x74, 0x3f, 0xd8, 0xf1, 0x32, 0xe9, 0xa8, 0xcb,
    0x8d, 0x3f, 0x2e, 0xc7, 0x4e, 0xc3, 0xc6, 0xad, 0x03, 0xea, 0x87, 0xff, 0x07, 0x06, 0xea, 0x4e,
    0xed, 0x3a, 0xc2, 0xaa, 0x50, 0x3f, 0xbb, 0x0b, 0xab, 0xe4, 0x84, 0x32, 0xde, 0xf0, 0xfc, 0xff,
    0x0e, 0x46, 0xe2, 0x91, 0x42, 0x57, 0x41, 0x59, 0x4a, 0x4c, 0x67, 0xf1, 0xf1, 0x77, 0x02, 0x95,
    0x5f, 0x38, 0xdb, 0xbe, 0x3e, 0x6f, 0xe7, 0xb0, 0xc7, 0x3f, 0x61, 0x49, 0x7f, 0x3e, 0x15, 0xc5,
    0x46, 0x13, 0xbd, 0xcc, 0x18, 0xc4, 0x26, 0x80, 0xce, 0xfc, 0x68, 0xec, 0x6d, 0xf3, 0xfd, 0xb4,
    0x32, 0xc3, 0xb6, 0xed, 0xb0, 0xff, 0xa9, 0x24, 0x99, 0xc0, 0x34, 0xc2, 0x7b, 0x8b, 0xd5, 0x54,
    0x7b, 0x34, 0x59, 0x03, 0x97, 0x01, 0x9f, 0x5b, 0xe8, 0x57, 0x4f, 0xdb, 0x28, 0x9a, 0xc5, 0x4d,
    0xf5, 0x6a, 0xcc, 0x82, 0x06, 0x8f, 0xf3, 0xd2, 0x17, 0x26, 0x18, 0x4f, 0xd2, 0x85, 0xe5, 0xfb,
    0x3a, 0x40, 0x59, 0xc9, 0x61, 0x1a, 0x29, 0x35, 0x41, 0x89, 0x71, 0xe5, 0x6a, 0x70, 0x88, 0x63,
    0x75, 0x32, 0x8b, 0x14, 0x68, 0x97, 0x61, 0x54, 0xd8, 0x49, 0xd0, 0x2a, 0x20, 0xc5, 0x92, 0xd4,
    0xf7, 0x18, 0xbc, 0xda, 0x3d, 0xff, 0x0d, 0xa3, 0x15, 0x82, 0x08, 0xa8, 0x57, 0x51, 0x0d, 0x71,
    0x93, 0x28, 0x4c, 0xb7, 0xd1, 0x26, 0xa4, 0x83, 0x4b, 0x87, 0xfd, 0x48, 0xd5, 0x69, 0xe9, 0x80,
    0xb5, 0x0f, 0xde, 0x93, 0xc9, 0xf1, 0x91, 0xc8, 0x90, 0x13, 0x4d, 0xa1, 0xdc, 0xa3, 0x91, 0x4d,
    0x91, 0x1f, 0xaf, 0x0d, 0x5d, 0x79, 0xe1, 0x38, 0x09, 0xe8, 0xe3, 0x6e, 0x31, 0xc9, 0x0b, 0x9d,
    0xdf, 0x94, 0xa6, 0x63, 0x6e, 0x8d, 0xe8, 0x61, 0xbb, 0xc0, 0xe7, 0xac, 0x4f, 0xee, 0x2e, 0x89,
    0xdd, 0x45, 0x0a, 0xc2, 0x9c, 0xe8, 0x30, 0xdf, 0x42, 0x75, 0x64, 0x23, 0x36, 0xa7, 0xbe, 0xcc,
    0x05, 0xf2, 0x4a, 0x49, 0xba, 0x90, 0xa3, 0xe3, 0xeb, 0x05, 0x1a, 0x9d, 0x50, 0x20, 0x3e, 0xf3,
    0xf3, 0x3f, 0x94, 0x24, 0xfa, 0x4e, 0xca, 0xc3, 0xaf, 0xe2, 0x0d, 0xe4, 0x49, 0x71, 0xaf, 0x00,
];
const TAG: [u8; 32] = [
    0x26, 0x48, 0x53, 0x3a, 0x81, 0x63, 0x05, 0x3f, 0x54, 0xab, 0x42, 0x72, 0x7b, 0xf9, 0xb8, 0xf8,
    0x0d, 0xd2, 0xc5, 0xa7, 0x33, 0xaf, 0xb6, 0x9a, 0x06, 0x21, 0x9d, 0x15, 0xca, 0xf4, 0x76, 0x73,
];
const ITERATIONS: u32 = 60_000;
const AAD: &[u8] = b"DE-GATE-V1\0";
const ENVELOPE_MAGIC: &[u8] = b"\x89DEv1\r\n\x1a\n";

struct Sealed<'a> {
    salt: &'a [u8; 16],
    nonce: &'a [u8; 12],
    ciphertext: &'a [u8],
    tag: &'a [u8; 32],
    iterations: u32,
}

pub(crate) fn reveal(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let sealed = Sealed {
        salt: &SALT,
        nonce: &NONCE,
        ciphertext: CIPHERTEXT,
        tag: &TAG,
        iterations: ITERATIONS,
    };
    let plaintext = open(key, &sealed)?;
    String::from_utf8(plaintext).ok()
}

fn open(key: &str, sealed: &Sealed<'_>) -> Option<Vec<u8>> {
    let (enc_key, mac_key) = derive_keys(key, sealed.salt, sealed.iterations);
    let tag = compute_tag(&mac_key, sealed.nonce, sealed.ciphertext);
    if !constant_time_eq(&tag, sealed.tag) {
        return None;
    }
    let mut plaintext = sealed.ciphertext.to_vec();
    chacha20_xor(&enc_key, sealed.nonce, 1, &mut plaintext);
    if !plaintext.starts_with(ENVELOPE_MAGIC) {
        return None;
    }
    Some(plaintext[ENVELOPE_MAGIC.len()..].to_vec())
}

fn derive_keys(passphrase: &str, salt: &[u8; 16], iterations: u32) -> ([u8; 32], [u8; 32]) {
    let master = pbkdf2_sha256(passphrase.as_bytes(), salt, iterations);
    let enc_key = hmac_sha256(&master, &[b"DE-GATE-V1:stream"]);
    let mac_key = hmac_sha256(&master, &[b"DE-GATE-V1:auth"]);
    (enc_key, mac_key)
}

fn compute_tag(mac_key: &[u8; 32], nonce: &[u8; 12], ciphertext: &[u8]) -> [u8; 32] {
    let mut message = Vec::with_capacity(AAD.len() + nonce.len() + ciphertext.len());
    message.extend_from_slice(AAD);
    message.extend_from_slice(nonce);
    message.extend_from_slice(ciphertext);
    hmac_sha256(mac_key, &[&message])
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8; 16], iterations: u32) -> [u8; 32] {
    let block_index = [0u8, 0, 0, 1];
    let mut u = hmac_sha256(password, &[salt.as_slice(), &block_index]);
    let mut output = u;
    for _ in 1..iterations.max(1) {
        u = hmac_sha256(password, &[&u]);
        for (out, byte) in output.iter_mut().zip(u.iter()) {
            *out ^= *byte;
        }
    }
    output
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; 64];
    let mut outer_pad = [0x5cu8; 64];
    for index in 0..64 {
        inner_pad[index] ^= key_block[index];
        outer_pad[index] ^= key_block[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    for part in parts {
        inner.update(part);
    }
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    let digest = outer.finalize();
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= *a ^ *b;
    }
    diff == 0
}

fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], counter_start: u32, data: &mut [u8]) {
    for (block_index, chunk) in data.chunks_mut(64).enumerate() {
        let counter = counter_start.wrapping_add(block_index as u32);
        let stream = chacha20_block(key, counter, nonce);
        for (byte, mask) in chunk.iter_mut().zip(stream.iter()) {
            *byte ^= *mask;
        }
    }
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for index in 0..8 {
        let offset = index * 4;
        state[4 + index] = u32::from_le_bytes([
            key[offset],
            key[offset + 1],
            key[offset + 2],
            key[offset + 3],
        ]);
    }
    state[12] = counter;
    for index in 0..3 {
        let offset = index * 4;
        state[13 + index] = u32::from_le_bytes([
            nonce[offset],
            nonce[offset + 1],
            nonce[offset + 2],
            nonce[offset + 3],
        ]);
    }
    let mut working = state;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }
    let mut output = [0u8; 64];
    for index in 0..16 {
        let word = working[index].wrapping_add(state[index]);
        output[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    output
}

#[inline]
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] ^= state[a];
    state[d] = state[d].rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] ^= state[c];
    state[b] = state[b].rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] ^= state[a];
    state[d] = state[d].rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] ^= state[c];
    state[b] = state[b].rotate_left(7);
}

#[cfg(test)]
fn seal_for_test(
    key: &str,
    message: &[u8],
    salt: &[u8; 16],
    nonce: &[u8; 12],
    iterations: u32,
) -> (Vec<u8>, [u8; 32]) {
    let (enc_key, mac_key) = derive_keys(key, salt, iterations);
    let mut plaintext = Vec::with_capacity(ENVELOPE_MAGIC.len() + message.len());
    plaintext.extend_from_slice(ENVELOPE_MAGIC);
    plaintext.extend_from_slice(message);
    chacha20_xor(&enc_key, nonce, 1, &mut plaintext);
    let tag = compute_tag(&mac_key, nonce, &plaintext);
    (plaintext, tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_matching_payload_and_rejects_other_keys() {
        let salt = [0x11u8; 16];
        let nonce = [0x22u8; 12];
        let iterations = 32;
        let (ciphertext, tag) = seal_for_test(
            "unit-test-key",
            b"synthetic round trip payload",
            &salt,
            &nonce,
            iterations,
        );
        let sealed = Sealed {
            salt: &salt,
            nonce: &nonce,
            ciphertext: &ciphertext,
            tag: &tag,
            iterations,
        };
        let opened = open("unit-test-key", &sealed).expect("matching key opens payload");
        assert_eq!(opened, b"synthetic round trip payload");
        assert!(open("wrong-key", &sealed).is_none());
        assert!(open("", &sealed).is_none());
        let mut tampered = ciphertext.clone();
        tampered[0] ^= 1;
        let sealed_tampered = Sealed {
            salt: &salt,
            nonce: &nonce,
            ciphertext: &tampered,
            tag: &tag,
            iterations,
        };
        assert!(open("unit-test-key", &sealed_tampered).is_none());
    }
}
