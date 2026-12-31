//! Downloads and verifies the four model archives included in the TinyWispr installer
//! (`silero_vad.onnx.gz`, `tinylid.bin.gz`, `tinypar.tpar.gz`, `en-ru-uk.tzf.gz`) into
//! `app/resources/models/` (or a custom directory passed as the first argument).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use tinywispr_core::packs::{DownloadOptions, DownloadState, catalog, download_gz, verify_gz_file};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dest_dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("app")
                .join("resources")
                .join("models")
        });

    std::fs::create_dir_all(&dest_dir)?;
    let cat = catalog();
    let cancel = AtomicBool::new(false);
    let opts = DownloadOptions::default();

    println!(
        "Fetching included model archives into {}",
        dest_dir.display()
    );
    for spec in cat.included_files() {
        let gz_name = format!("{}.gz", spec.file);
        let gz_path = dest_dir.join(&gz_name);
        if gz_path.exists() && verify_gz_file(&gz_path, &spec).is_ok() {
            println!(
                "  [ok] {gz_name} ({} bytes, already verified)",
                spec.gz_bytes
            );
            continue;
        }
        let url = cat.url_for(&spec.file);
        println!(
            "  [dl] {gz_name} ({:.2} MB) ...",
            spec.gz_bytes as f64 / 1_000_000.0
        );
        download_gz(&gz_name, &url, &spec, &gz_path, &cancel, &opts, |p| {
            if p.state == DownloadState::Waiting
                && let Some(msg) = p.message
            {
                eprintln!("       {gz_name}: {msg}");
            }
        })?;
        println!("  [ok] {gz_name} verified ({})", &spec.gz_sha256[..12]);
    }
    println!("All included model archives are ready.");
    Ok(())
}
