$ErrorActionPreference = 'Stop'
$homeDir = Split-Path -Parent $PSScriptRoot
$cache = Join-Path $homeDir '.local'
$env:CARGO_HOME = Join-Path $cache 'cargo'
$env:CARGO_TARGET_DIR = Join-Path $cache 'cargo-build'
if (!$env:RUSTFLAGS -and !$env:CARGO_ENCODED_RUSTFLAGS) {
    $env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$homeDir=PrintDock"
}
$env:TMP = Join-Path $cache 'rust-temp'
$env:TEMP = $env:TMP
New-Item -ItemType Directory -Path $env:TMP -Force | Out-Null
$manifest = Join-Path $PSScriptRoot 'Cargo.toml'
cargo test --release --locked --manifest-path $manifest
if ($LASTEXITCODE -ne 0) { throw 'PrintDock tests failed.' }
cargo build --release --locked --manifest-path $manifest
if ($LASTEXITCODE -ne 0) { throw 'PrintDock build failed.' }
Copy-Item -LiteralPath "$env:CARGO_TARGET_DIR\release\printdock.exe" -Destination "$homeDir\PrintDock.exe" -Force
