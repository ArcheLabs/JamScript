extern crate alloc as jam_alloc;
type Bytes=jam_alloc::vec::Vec<u8>;
type Pending=jam_alloc::vec::Vec<(Bytes,Bytes)>;

fn map_key(prefix:&[u8], address:[u8;32])->Bytes {
    let mut key=prefix.to_vec();
    key.extend_from_slice(&address);
    key
}
fn staged_read(pending:&Pending,load:&impl Fn(&[u8])->Option<Bytes>,key:&[u8])->Option<Bytes>{
    match pending.iter().find(|(k,_)|k==key){
        Some((_,v))=>Some(v.clone()),
        None=>load(key),
    }
}
fn stage(pending:&mut Pending,key:Bytes,value:Bytes){
    if let Some((_,v))=pending.iter_mut().find(|(k,_)|*k==key){
        *v=value;
    }else{
        pending.push((key,value));
    }
}
