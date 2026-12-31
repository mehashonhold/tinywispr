//! Checks that the included models are there, and gives the program its icon, version and manifest.

use std::path::Path;

const INCLUDED_MODELS: &[&str] = &[
    "silero_vad.onnx.gz",
    "tinylid.bin.gz",
    "tinypar.tpar.gz",
    "en-ru-uk.tzf.gz",
];

fn main() {
    println!("cargo:rerun-if-changed=resources/models");
    let models_dir = Path::new("resources/models");
    let missing: Vec<&str> = INCLUDED_MODELS
        .iter()
        .copied()
        .filter(|name| !models_dir.join(name).is_file())
        .collect();
    if !missing.is_empty() {
        panic!(
            "Missing bundled model archive(s) in app/resources/models/: {}. \
             Run `cargo run -p tinywispr-core --example fetch_included` first.",
            missing.join(", ")
        );
    }

    for file in [
        "app.rc",
        "app.manifest",
        "icons/icon.ico",
        "icons/icon-on-dark.ico",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let numbers = format!(
        "VERSION_NUMBERS={},{},{},0",
        env("CARGO_PKG_VERSION_MAJOR"),
        env("CARGO_PKG_VERSION_MINOR"),
        env("CARGO_PKG_VERSION_PATCH")
    );
    let text = format!("VERSION_TEXT=\"{}\"", env("CARGO_PKG_VERSION"));
    embed_resource::compile_for("app.rc", ["tinywispr"], [numbers, text])
        .manifest_required()
        .expect("compile app.rc");
}
