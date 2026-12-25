use std::{fs, path::Path};

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI compiles");
    telegram_keys(Path::new("../../telegram-keys.txt"));
}

/// Builds the keys in when the ignored file has them; otherwise the app asks for them once.
fn telegram_keys(file: &Path) {
    println!("cargo:rerun-if-changed=build.rs");
    // Naming a file that does not exist would run this on every build.
    let Ok(text) = fs::read_to_string(file) else { return };
    println!("cargo:rerun-if-changed={}", file.display());
    let value = |name| {
        let line = text.lines().find_map(|line| line.trim().strip_prefix(name)?.trim_start().strip_prefix('='));
        line.map(str::trim).filter(|value| !value.is_empty())
    };
    if let (Some(id), Some(hash)) = (value("api_id"), value("api_hash")) {
        println!("cargo:rustc-env=TELEGRAM_API_ID={id}");
        println!("cargo:rustc-env=TELEGRAM_API_HASH={hash}");
    }
}
