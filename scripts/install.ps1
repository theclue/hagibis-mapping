#Requires -Version 5.1
# install.ps1 — install Hagibis Mapping on Windows (per-user, no admin).
#
# Copies the three exes to %LOCALAPPDATA%\Programs\HagibisMapping and
# registers the agent for auto-start at logon via the HKCU Run key
# (the Windows counterpart of the macOS LaunchAgent). Optionally starts
# the tray GUI too.
#
# Usage (from the unzipped dist folder or the repo root after a build):
#   powershell -ExecutionPolicy Bypass -File scripts\install.ps1 [-StartGui] [-SourceDir <dir>]

[CmdletBinding()]
param(
    [switch]$StartGui,
    [string]$SourceDir
)

$ErrorActionPreference = 'Stop'

if (-not $SourceDir) {
    $candidates = @(
        (Join-Path $PSScriptRoot '..\target\x86_64-pc-windows-msvc\release'),
        (Join-Path $PSScriptRoot '..\target\release'),
        $PSScriptRoot
    )
    foreach ($c in $candidates) {
        if (Test-Path (Join-Path $c 'hagibis-agent.exe')) { $SourceDir = $c; break }
    }
}
if (-not $SourceDir -or -not (Test-Path (Join-Path $SourceDir 'hagibis-agent.exe'))) {
    throw "hagibis-agent.exe not found. Pass -SourceDir <dir with the built exes>."
}

$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\HagibisMapping'
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
foreach ($exe in 'hagibis-agent.exe', 'hagibis_hub_mapper.exe', 'hagibis-gui.exe') {
    $src = Join-Path $SourceDir $exe
    if (Test-Path $src) { Copy-Item -Force $src (Join-Path $InstallDir $exe) }
}

# Per-user app-data dirs (config lives in %APPDATA%\override-hub,
# logs in %LOCALAPPDATA%\override-hub\logs — created by the agent itself,
# but pre-create so ACLs are inherited early).
New-Item -ItemType Directory -Force -Path (Join-Path $env:APPDATA 'override-hub') | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $env:LOCALAPPDATA 'override-hub\logs') | Out-Null

# Auto-start the agent at logon (HKCU Run — per-user, no elevation).
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
New-Item -Path $RunKey -Force | Out-Null
Set-ItemProperty -Path $RunKey -Name 'HagibisMappingAgent' -Value ('"' + (Join-Path $InstallDir 'hagibis-agent.exe') + '"')

Write-Host "Installed to $InstallDir"
Write-Host "Agent auto-start registered (HKCU Run: HagibisMappingAgent)."

# Start the agent now (so the pipe exists immediately) unless already running.
if (-not (Get-Process -Name 'hagibis-agent' -ErrorAction SilentlyContinue)) {
    Start-Process -FilePath (Join-Path $InstallDir 'hagibis-agent.exe') -WindowStyle Hidden
    Write-Host "hagibis-agent.exe started."
} else {
    Write-Host "hagibis-agent.exe already running."
}

if ($StartGui) {
    Start-Process -FilePath (Join-Path $InstallDir 'hagibis-gui.exe')
    Write-Host "Tray GUI started."
}

Write-Host ""
Write-Host "Next steps:"
Write-Host "  1. Connect the Hagibis UC-1102AG hub."
Write-Host "  2. Trust it (TOFU):  hagibis_hub_mapper.exe discover --config-index 0"
Write-Host "     then pin with --pin --identity-index 0 (see: hagibis_hub_mapper.exe --help)."
Write-Host "  3. Start the engine: hagibis_hub_mapper.exe start"
Write-Host "  4. Edit mappings in %APPDATA%\override-hub\config.toml (profiles key on the"
Write-Host "     foreground exe name, e.g. app_id = `"chrome`")."
