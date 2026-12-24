//! Compresses the bundled model catalog, which repeats long instructions for each model.

use std::error::Error;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=models.json");
    let models =
        std::fs::read(PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("models.json"))?;
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("models.json.zst");
    std::fs::write(out, zstd::bulk::compress(&models, /*level*/ 19)?)?;
    Ok(())
}
