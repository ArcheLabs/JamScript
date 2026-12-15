extern crate alloc as jam_alloc;
fn apply_bytes(p:&[u8],load:impl Fn(&[u8])->Option<jam_alloc::vec::Vec<u8>>,mut save:impl FnMut(&[u8],&[u8]))->Option<()>{
    apply(p,|k|load(k).map(|v|u64::from_le_bytes(v.try_into().expect("invalid storage"))),
        |k,v|save(k,&v.to_le_bytes()))
}
