$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'Rust/Cargo is required. Install it from https://rustup.rs/.' }
Write-Host 'Building portable Windows x64 release...'
cargo build --release --package plumeimpactor
New-Item -ItemType Directory -Force -Path dist | Out-Null
Copy-Item target/release/plumeimpactor.exe dist/Impactor.exe -Force
if (Test-Path target/release/plumeimpactor.pdb) { Copy-Item target/release/plumeimpactor.pdb dist/ -Force }
Write-Host 'Build complete: dist/Impactor.exe'
