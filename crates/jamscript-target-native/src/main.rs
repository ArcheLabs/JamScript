fn main() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().ok_or("expected service.ts")?;
    let source = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let program = jamscript_target_native::compile(&source)?;
    if let Some(path) = args.next() {
        std::fs::write(path, program.abi.to_string()).map_err(|e| e.to_string())?;
    }
    println!("{}", program.rust);
    Ok(())
}
