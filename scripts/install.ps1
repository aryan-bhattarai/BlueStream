<#
.SYNOPSIS
  Install (or uninstall) bluestream for the current Windows user. No admin rights needed.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1              # build from source + install
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Autostart   # also start at sign-in
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Uninstall   # remove (keeps your data)
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Uninstall -Purge   # also delete data

  Binaries are taken from (first match): -From <folder>, the folder this script is in
  (release zip layout), or target\release after `cargo build --release`.
#>
param(
  [string]$From,
  [switch]$Autostart,
  [switch]$Uninstall,
  [switch]$Purge,
  [switch]$NoLaunch
)
$ErrorActionPreference = 'Stop'
$Dest     = Join-Path $env:LOCALAPPDATA 'Programs\bluestream'
$Data     = Join-Path $env:APPDATA 'bluestream'
$Shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\bluestream.lnk'
$RunKey   = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

function Stop-Bluestream {
  Get-Process bluestream -ErrorAction SilentlyContinue | Stop-Process -Force
  Start-Sleep -Milliseconds 500
}

function Set-UserPath([bool]$add) {
  $path = [Environment]::GetEnvironmentVariable('Path', 'User')
  $parts = @($path -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ne $Dest.TrimEnd('\')) })
  if ($add) { $parts += $Dest }
  [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
}

if ($Uninstall) {
  Stop-Bluestream
  Remove-ItemProperty -Path $RunKey -Name 'bluestream' -ErrorAction SilentlyContinue
  Remove-Item $Shortcut -ErrorAction SilentlyContinue
  Set-UserPath $false
  Remove-Item $Dest -Recurse -Force -ErrorAction SilentlyContinue
  if ($Purge) { Remove-Item $Data -Recurse -Force -ErrorAction SilentlyContinue }
  Write-Host "bluestream uninstalled$(if ($Purge) { ' (data deleted)' } else { "; your data is still in $Data" })."
  return
}

# Locate binaries -------------------------------------------------------------
# Prefer: -From, then a release-zip layout (exe next to this script), then a
# fresh cargo build (so a `git pull` is never installed stale), then an
# existing target\release.
$repo = Split-Path $PSScriptRoot -Parent
$src = @($From, $PSScriptRoot) | Where-Object { $_ -and (Test-Path (Join-Path $_ 'bluestream.exe')) } | Select-Object -First 1
if (-not $src -and (Get-Command cargo -ErrorAction SilentlyContinue)) {
  Write-Host 'Building bluestream (release)...'
  Push-Location $repo
  try { cargo build --release -p bluestream; if ($LASTEXITCODE) { throw 'cargo build failed' } } finally { Pop-Location }
}
if (-not $src -and (Test-Path (Join-Path $repo 'target\release\bluestream.exe'))) { $src = Join-Path $repo 'target\release' }
if (-not $src) {
  throw "No bluestream.exe found and Rust is not installed. Install Rust from https://rustup.rs or download a release zip."
}

# Install ---------------------------------------------------------------------
Stop-Bluestream
New-Item -ItemType Directory -Force $Dest | Out-Null
Copy-Item (Join-Path $src 'bluestream.exe'), (Join-Path $src 'bluestream-cli.exe') $Dest -Force
Set-UserPath $true

$shell = New-Object -ComObject WScript.Shell
$lnk = $shell.CreateShortcut($Shortcut)
$lnk.TargetPath = Join-Path $Dest 'bluestream.exe'
$lnk.WorkingDirectory = $Dest
$lnk.Description = 'bluestream - send text between your computers'
$lnk.Save()

if ($Autostart) {
  Set-ItemProperty -Path $RunKey -Name 'bluestream' -Value "`"$(Join-Path $Dest 'bluestream.exe')`" --background"
}

Write-Host "Installed to $Dest"
Write-Host ' - Start menu: "bluestream"   - tray icon + panel (Ctrl+Alt+B)'
Write-Host ' - bluestream-cli is on your PATH (open a new terminal)'
Write-Host ' - Agents: run  bluestream-cli setup-agent'
if (-not $NoLaunch) { Start-Process (Join-Path $Dest 'bluestream.exe') }
