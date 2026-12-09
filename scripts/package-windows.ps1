param([string]$Target = "x86_64-pc-windows-msvc")
$ErrorActionPreference = "Stop"
Push-Location (Join-Path $PSScriptRoot "..")
try {
    cargo build --locked --release --target $Target
    if ($LASTEXITCODE -ne 0) { throw "Input Hop build failed." }
    New-Item -ItemType Directory -Force -Path "dist" | Out-Null
    Copy-Item "target/$Target/release/input-hop.exe" "dist/Input Hop.exe"
    Get-Item "dist/Input Hop.exe"
} finally {
    Pop-Location
}
