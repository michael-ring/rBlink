fn main() -> Result<(), std::env::VarError> {
    let target = std::env::var("TARGET")?;
    println!("cargo:rustc-env=RBLINK_TARGET={target}");
    Ok(())
}
