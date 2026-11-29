#Requires -Version 5.1
# uninstall.ps1 — remove the per-user Hagibis Mapping installation.

[CmdletBinding()]
param()

$ErrorActionPreference = 'Continue'

$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (Get-ItemProperty -Path $RunKey -Name 'HagibisMappingAgent' -ErrorAction SilentlyContinue) {
    Remove-ItemProperty -Path $RunKey -Name 'HagibisMappingAgent'
    Write-Host "Removed HKCU Run entry."
}

foreach ($name in 'hagibis-agent', 'hagibis-gui') {
    $p = Get-Process -Name $name -ErrorAction SilentlyContinue
    if ($p) { Stop-Process -Name $name -Force; Write-Host "Stopped $name.exe" }
}

$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\HagibisMapping'
if (Test-Path $InstallDir) {
    Remove-Item -Recurse -Force $InstallDir
    Write-Host "Removed $InstallDir"
}

Write-Host "Kept (delete manually if unwanted):"
Write-Host "  config: $env:APPDATA\override-hub\config.toml"
Write-Host "  logs:   $env:LOCALAPPDATA\override-hub\logs"
