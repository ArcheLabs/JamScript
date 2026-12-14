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

// The tag and signing prefix are disjoint from untagged Ed25519 v1.
#[cfg(feature = "dual")]
pub fn verify_dual<'a>(
    domain: &[u8; 32],
    sid: u32,
    packet: &'a [u8],
    signer: fn(&[u8]) -> Option<&[u8; 32]>,
) -> Option<&'a [u8]> {
    let (&tag, rest) = packet.split_first()?;
    let (pk_len, sig_len) = match tag {
        0 => (32, 64),
        #[cfg(feature = "browser-wallets")]
        3 => (20, 65),
        #[cfg(feature = "browser-wallets")]
        4 => (
            32,
            match rest.get(32)? {
                0 | 1 => 65,
                2 => 66,
                _ => return None,
            },
        ),
        5 => (1952, 3309),
        _ => return None,
    };
    let (pk, rest) = rest.split_at_checked(pk_len)?;
    let (sig, body) = rest.split_at_checked(sig_len)?;
    let from = signer(body.get(8..)?)?;
    let mut msg = b"JAMSCRIPT_NATIVE_DUAL_V1".to_vec();
    msg.push(tag);
    msg.extend_from_slice(domain);
    msg.extend_from_slice(&sid.to_le_bytes());
    msg.extend_from_slice(body);
    if &dual_address(tag, pk)? != from {
        return None;
    }
    #[cfg(feature = "browser-wallets")]
    if matches!(tag, 3 | 4) {
        let owner = ownership_core::Ownership::new(
            ownership_core::OwnershipKind::try_from(tag).ok()?,
            pk.to_vec(),
        )
        .ok()?;
        let commitment = jamscript_crypto::blake2_256(&msg);
        if tag == 3 {
            jamscript_crypto::verify_evm_ownership(&owner, sig, domain, &commitment).ok()?;
        } else {
            if sig[0] == 0
                && VerifyingKey::from_bytes(pk.try_into().ok()?)
                    .ok()?
                    .is_weak()
            {
                return None;
            }
            jamscript_crypto::verify_polkadot_ownership(&owner, sig, &commitment).ok()?;
        }
        return Some(body);
    }
    if tag == 0 {
        VerifyingKey::from_bytes(pk.try_into().ok()?)
            .ok()?
            .verify_strict(&msg, &Signature::from_slice(sig).ok()?)
            .ok()?;
    } else {
        jamscript_crypto::verify_ml_dsa_65(pk, sig, &msg).ok()?;
    }
    Some(body)
}

#[cfg(feature = "dual")]
pub fn dual_address(tag: u8, pk: &[u8]) -> Option<[u8; 32]> {
    let browser = cfg!(feature = "browser-wallets") && matches!((tag, pk.len()), (3, 20) | (4, 32));
    if !browser && !matches!((tag, pk.len()), (0, 32) | (5, 1952)) {
        return None;
    }
    let mut id = b"JAMSCRIPT_NATIVE_ADDRESS_V1".to_vec();
    id.push(tag);
    id.extend_from_slice(pk);
    let mut address = jamscript_crypto::blake2_256(&id);
    address[0] = tag;
    Some(address)
}
