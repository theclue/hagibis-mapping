# build.ps1 — thin wrapper around `cargo build` for the Windows backend.
#
# Usage:
#   .\scripts\build.ps1            # debug build
#   .\scripts\build.ps1 -Release   # release build
#
# Prerequisites: Rust toolchain (MSVC target) — see README "Build su Windows".

param(
    [switch]$Release
)

$ErrorActionPreference = "Stop"

Write-Host "==============================================" -ForegroundColor Cyan
Write-Host "  override-hub — cargo build (Windows)" -ForegroundColor Cyan
Write-Host "  profile: $(if ($Release) { 'release' } else { 'debug' })" -ForegroundColor Cyan
Write-Host "==============================================" -ForegroundColor Cyan

if ($Release) {
    cargo build --release
} else {
    cargo build
}

if ($LASTEXITCODE -ne 0) {
    Write-Host "Build FAILED (exit $LASTEXITCODE)" -ForegroundColor Red
    exit $LASTEXITCODE
}

Write-Host "Build OK." -ForegroundColor Green