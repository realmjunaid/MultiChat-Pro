# Builds the app for others: no paths of this PC inside, and no Visual C++ runtime needed.
# Result: target\next\release\app-ui.exe
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$rustup = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { "$env:USERPROFILE\.rustup" }
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-Ctarget-feature=+crt-static'
    "--remap-path-prefix=$env:USERPROFILE=home"
    "--remap-path-prefix=$rustup=rustup"
    "--remap-path-prefix=$cargo=cargo"
    "--remap-path-prefix=$root=app"
) -join [char]0x1f
cargo build --release --locked -p app-ui --manifest-path "$root\Cargo.toml" --target-dir "$root\target\next"
exit $LASTEXITCODE
