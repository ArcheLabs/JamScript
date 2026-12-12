extern crate alloc;
#[path = "../src/auth.rs"]
mod auth;
use ed25519_dalek::{Signer, SigningKey};

#[test]
fn signed_fields_are_bound() {
    let key = SigningKey::from_bytes(&[7; 32]);
    let from = key.verifying_key().to_bytes();
    let domain = [5; 32];
    let body = b"nonce and action";
    let message = [
        b"JAMSCRIPT_NATIVE_ED25519_V1".as_slice(),
        &domain,
        &3u32.to_le_bytes(),
        body,
    ]
    .concat();
    let mut packet = [key.sign(&message).to_bytes().as_slice(), body].concat();
    assert!(auth::verify(&domain, 3, &from, &packet).is_some());
    assert!(auth::verify(&domain, 4, &from, &packet).is_none());
    assert!(auth::verify(&[6; 32], 3, &from, &packet).is_none());
    assert!(auth::verify(&domain, 3, &[0; 32], &packet).is_none());
    assert!(auth::verify(&domain, 3, &from, &packet[..63]).is_none());
    packet[64] ^= 1;
    assert!(auth::verify(&domain, 3, &from, &packet).is_none());
}

#[test]
fn nonce_is_exact_and_never_wraps() {
    assert_ne!(auth::nonce_key(&[1; 32]), auth::nonce_key(&[2; 32]));
    let next = auth::advance(None, &[0; 8]).unwrap();
    assert_eq!(next, 1u64.to_le_bytes());
    assert!(auth::advance(Some(&next), &[0; 8]).is_none());
    assert!(auth::advance(None, &next).is_none());
    assert!(auth::advance(Some(&[0; 7]), &[0; 8]).is_none());
    assert!(auth::advance(Some(&[255; 8]), &[255; 8]).is_none());
}
