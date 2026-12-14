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

#[cfg(feature = "dual")]
fn sender(call: &[u8]) -> Option<&[u8; 32]> {
    call.try_into().ok()
}

#[test]
#[cfg(feature = "dual")]
fn dual_wallet_context_and_key_binding() {
    use fips204::{
        ml_dsa_65,
        traits::{KeyGen, SerDes, Signer as MlSigner},
    };
    let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&[6; 32]);
    let pk = pk.into_bytes();
    let ed = SigningKey::from_bytes(&[7; 32]);
    let epk = ed.verifying_key().to_bytes();
    let domain = [8u8; 32];
    for (tag, public) in [(0u8, &epk[..]), (5, &pk[..])] {
        let from = auth::dual_address(tag, public).unwrap();
        assert_eq!(from[0], tag);
        let body = [&[0u8; 8][..], &from].concat();
        let message = [
            b"JAMSCRIPT_NATIVE_DUAL_V1".as_slice(),
            &[tag],
            &domain,
            &4u32.to_le_bytes(),
            &body,
        ]
        .concat();
        let sig = if tag == 0 {
            ed.sign(&message).to_bytes().to_vec()
        } else {
            sk.try_sign_with_seed(&[9; 32], &message, jamscript_crypto::ML_DSA_65_CONTEXT)
                .unwrap()
                .to_vec()
        };
        let packet = [&[tag][..], public, &sig, &body].concat();
        assert_eq!(
            auth::verify_dual(&domain, 4, &packet, sender),
            Some(body.as_slice())
        );
        assert!(auth::verify_dual(&domain, 3, &packet, sender).is_none());
        assert!(auth::verify_dual(&[0; 32], 4, &packet, sender).is_none());
        for n in [0, 1, public.len() + 1, packet.len() - 1] {
            assert!(auth::verify_dual(&domain, 4, &packet[..n], sender).is_none());
        }
        for n in [0, 1, public.len() + 1, packet.len() - 40, packet.len() - 1] {
            let mut bad = packet.clone();
            bad[n] ^= 1;
            assert!(auth::verify_dual(&domain, 4, &bad, sender).is_none());
        }
    }
}

#[test]
#[cfg(feature = "browser-wallets")]
fn polkadot_wrapped_raw_signature_is_bound_to_service() {
    let key = SigningKey::from_bytes(&[8; 32]);
    let pk = key.verifying_key().to_bytes();
    let from = auth::dual_address(4, &pk).unwrap();
    let body = [&[0u8; 8][..], &from].concat();
    let domain = [9u8; 32];
    let message = [
        b"JAMSCRIPT_NATIVE_DUAL_V1".as_slice(),
        &[4],
        &domain,
        &7u32.to_le_bytes(),
        &body,
    ]
    .concat();
    let digest = jamscript_crypto::blake2_256(&message);
    let wrapped = [b"<Bytes>".as_slice(), &digest, b"</Bytes>"].concat();
    let proof = key.sign(&wrapped).to_bytes();
    let packet = [&[4u8][..], &pk, &[0], &proof, &body].concat();
    assert_eq!(
        auth::verify_dual(&domain, 7, &packet, sender),
        Some(body.as_slice())
    );
    assert!(auth::verify_dual(&domain, 8, &packet, sender).is_none());
    assert!(auth::verify_dual(&[0; 32], 7, &packet, sender).is_none());
    for length in 0..packet.len() {
        assert!(auth::verify_dual(&domain, 7, &packet[..length], sender).is_none());
    }
}
