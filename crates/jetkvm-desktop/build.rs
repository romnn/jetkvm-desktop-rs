//! Puts the manifest into the program for Windows.

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed=windows.manifest");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest_file("windows.manifest")?;
    }
    Ok(())
}
