use alloc::vec::Vec;
use ed25519_dalek::{Signature, VerifyingKey};

pub fn verify(domain: &[u8; 32], sid: u32, from: &[u8; 32], envelope: &[u8]) -> Option<()> {
    let (sig, body) = envelope.split_at_checked(64)?;
    let mut message = b"JAMSCRIPT_NATIVE_ED25519_V1".to_vec();
    message.extend_from_slice(domain);
    message.extend_from_slice(&sid.to_le_bytes());
    message.extend_from_slice(body);
    VerifyingKey::from_bytes(from)
        .ok()?
        .verify_strict(&message, &Signature::from_slice(sig).ok()?)
        .ok()
}

pub fn nonce_key(from: &[u8; 32]) -> Vec<u8> {
    let mut key = b"\0nonce/v1".to_vec();
    key.extend_from_slice(from);
    key
}

pub fn advance(raw: Option<&[u8]>, nonce: &[u8]) -> Option<[u8; 8]> {
    let expected = match raw {
        None => 0,
        Some(bytes) => u64::from_le_bytes(bytes.try_into().ok()?),
    };
    (nonce == expected.to_le_bytes()).then_some(())?;
    Some(expected.checked_add(1)?.to_le_bytes())
}
