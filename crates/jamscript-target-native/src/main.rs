fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected service.ts")?;
    let source = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let domain = match std::env::var_os("JAM_SIGNING_DOMAIN") {
        None => None,
        Some(raw) => {
            let raw = raw.to_str().ok_or("invalid domain")?;
            if raw.len() != 64 || !raw.is_ascii() {
                return Err("expected 64 hex digits for JAM_SIGNING_DOMAIN".into());
            }
            let mut d = [0; 32];
            for (i, b) in d.iter_mut().enumerate() {
                *b =
                    u8::from_str_radix(&raw[2 * i..2 * i + 2], 16).map_err(|_| "invalid domain")?;
            }
            Some(d)
        }
    };
    let dual = match std::env::var_os("JAM_WALLET_PROFILE") {
        None => false,
        Some(profile) if profile == "dual-v1" => true,
        _ => return Err("unknown JAM_WALLET_PROFILE".into()),
    };
    let program = jamscript_target_native::compile_wallet(&source, domain, dual)?;
    if let Some(path) = args.next() {
        std::fs::write(path, program.abi.to_string()).map_err(|e| e.to_string())?;
    }
    println!("{}", program.rust);
    Ok(())
}
