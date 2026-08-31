# coverage.ps1 — thin wrapper around `cargo llvm-cov` for the Windows backend.
#
# Usage:
#   .\scripts\coverage.ps1
#
# Generates lcov.info (LCOV format) in the repo root.
# Prerequisites: cargo-llvm-cov (https://github.com/taiki-e/cargo-llvm-cov).

$ErrorActionPreference = "Stop"

Write-Host "==============================================" -ForegroundColor Cyan
Write-Host "  override-hub — cargo llvm-cov (Windows)" -ForegroundColor Cyan
Write-Host "  output: lcov.info" -ForegroundColor Cyan
Write-Host "==============================================" -ForegroundColor Cyan

cargo llvm-cov --lib --lcov --output-path lcov.info --ignore-filename-regex 'src/backend/(macos|windows)/'

if ($LASTEXITCODE -ne 0) {
    Write-Host "Coverage FAILED (exit $LASTEXITCODE)" -ForegroundColor Red
    exit $LASTEXITCODE
}

Write-Host "Coverage OK — lcov.info written." -ForegroundColor Green