<#
.SYNOPSIS
  Install bluestream for the current Windows user, then run the setup wizard.
  No admin rights needed (except to install missing build tools).

.EXAMPLE
  git clone https://github.com/aryan-bhattarai/BlueStream; cd BlueStream
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1                # everything
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Role main     # answer the first question
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -NoSetup       # install only
  powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Uninstall [-Purge]

  Builds from source (installing Rust and the C++ build tools with winget if they
  are missing), installs to %LOCALAPPDATA%\Programs\bluestream, adds a Start-menu
  entry, puts bluestream-cli on PATH, starts at sign-in, then runs
  `bluestream-cli setup`.
#>
param(
  [string]$From,
  [string]$Role,
  [switch]$Yes,
  [switch]$NoSetup,
  [switch]$NoAutostart,
  [switch]$Uninstall,
  [switch]$Purge,
  [switch]$NoLaunch
)
$ErrorActionPreference = 'Stop'
$Dest     = Join-Path $env:LOCALAPPDATA 'Programs\bluestream'
$Data     = Join-Path $env:APPDATA 'bluestream'
$Shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\bluestream.lnk'
$RunKey   = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'

function Say($t) { Write-Host "==> $t" -ForegroundColor Cyan }
function Confirm-Step($q) { if ($Yes) { return $true }; $a = Read-Host "$q [Y/n]"; return (-not $a) -or ($a -match '^[Yy]') }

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

function Update-SessionPath {
  $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User') + ";$env:USERPROFILE\.cargo\bin"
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

# ---- prerequisites -----------------------------------------------------------
function Install-Prerequisites {
  Update-SessionPath
  if (Get-Command cargo -ErrorAction SilentlyContinue) { return }
  Say 'Rust is not installed (needed once, to build bluestream).'
  if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
    throw 'Install Rust from https://rustup.rs (and the "Desktop development with C++" build tools), then run this script again.'
  }
  if (-not (Confirm-Step 'Install Rust and the Visual C++ build tools now with winget?')) { throw 'Rust is required to build.' }
  winget install --id Microsoft.VisualStudio.2022.BuildTools -e --accept-source-agreements --accept-package-agreements `
    --override '--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
  winget install --id Rustlang.Rustup -e --accept-source-agreements --accept-package-agreements
  Update-SessionPath
  if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'Rust was installed but cargo is not on PATH yet: open a new terminal and run this script again.' }
}

# ---- locate or build binaries ------------------------------------------------
$repo = Split-Path $PSScriptRoot -Parent
$src = @($From, $PSScriptRoot) | Where-Object { $_ -and (Test-Path (Join-Path $_ 'bluestream.exe')) } | Select-Object -First 1
if (-not $src) {
  Install-Prerequisites
  Say 'Building bluestream (release) - the first build takes a few minutes...'
  Push-Location $repo
  try { cargo build --release -p bluestream; if ($LASTEXITCODE) { throw 'cargo build failed' } } finally { Pop-Location }
  $src = Join-Path $repo 'target\release'
}

# ---- install -----------------------------------------------------------------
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

if (-not $NoAutostart) {
  Set-ItemProperty -Path $RunKey -Name 'bluestream' -Value "`"$(Join-Path $Dest 'bluestream.exe')`" --background"
}
Say "Installed to $Dest (Start menu: bluestream; bluestream-cli on PATH in new terminals)"

# Start in the background so the wizard can talk to it.
Start-Process (Join-Path $Dest 'bluestream.exe') -ArgumentList '--background'
$cli = Join-Path $Dest 'bluestream-cli.exe'
for ($i = 0; $i -lt 30; $i++) { & $cli status *> $null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 300 }

if (-not $NoSetup) {
  $setupArgs = @('setup')
  if ($Role) { $setupArgs += @('--role', $Role) }
  if ($Yes) { $setupArgs += '--yes' }
  & $cli @setupArgs
  if ($LASTEXITCODE) { Write-Warning 'Setup did not finish; run  bluestream-cli setup  to try again.' }
}
if (-not $NoLaunch) { Start-Process (Join-Path $Dest 'bluestream.exe') }   # opens the panel
