# test.ps1 — thin wrapper around `cargo test` (lib + integration) for the Windows backend.
#
# Usage:
#   .\scripts\test.ps1             # run all tests (lib + integration)
#   .\scripts\test.ps1 -Filter foo # run only tests matching "foo"
#
# Prerequisites: Rust toolchain (MSVC target) — see README "Build su Windows".

param(
    [string]$Filter = ""
)

$ErrorActionPreference = "Stop"

Write-Host "==============================================" -ForegroundColor Cyan
Write-Host "  override-hub — cargo test (Windows)" -ForegroundColor Cyan
Write-Host "  filter: $(if ($Filter) { $Filter } else { '(all)' })" -ForegroundColor Cyan
Write-Host "==============================================" -ForegroundColor Cyan

if ($Filter) {
    cargo test -- $Filter
} else {
    cargo test
}

if ($LASTEXITCODE -ne 0) {
    Write-Host "Tests FAILED (exit $LASTEXITCODE)" -ForegroundColor Red
    exit $LASTEXITCODE
}

Write-Host "Tests OK." -ForegroundColor Green