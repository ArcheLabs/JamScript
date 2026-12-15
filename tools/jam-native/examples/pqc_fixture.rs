// Public test fixture only. No secret material is accepted or exported.
use fips204::{
    ml_dsa_65,
    traits::{KeyGen, SerDes, Signer},
};
use std::io::{Read, Write};

fn main() {
    let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&[3; 32]);
    let mut msg = Vec::new();
    std::io::stdin().read_to_end(&mut msg).unwrap();
    let mut out = std::io::stdout().lock();
    out.write_all(&pk.into_bytes()).unwrap();
    if !msg.is_empty() {
        let sig = sk
            .try_sign_with_seed(&[4; 32], &msg, jamscript_crypto::ML_DSA_65_CONTEXT)
            .unwrap();
        out.write_all(&sig).unwrap();
    }
}
