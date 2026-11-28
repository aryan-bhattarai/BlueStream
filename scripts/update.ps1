<#
.SYNOPSIS
  Update an installed bluestream to the latest version on GitHub.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\update.ps1              # pull, rebuild what changed, reinstall, restart
  powershell -ExecutionPolicy Bypass -File scripts\update.ps1 -Check       # only say whether an update is available
  powershell -ExecutionPolicy Bypass -File scripts\update.ps1 -NoRestart   # install but leave the running app alone

  Run it from the clone you installed from. Cargo recompiles only the crates whose
  source (or dependencies) changed, and the installed files are replaced only if the
  new build differs. Afterwards build files for dependencies that are no longer used
  are deleted. Your settings, keys, profile and history are not touched.
#>
param(
  [switch]$Check,
  [switch]$NoRestart,
  [switch]$Resumed
)
$ErrorActionPreference = 'Stop'
$Dest = Join-Path $env:LOCALAPPDATA 'Programs\bluestream'
$Repo = Split-Path $PSScriptRoot -Parent

function Say($t) { Write-Host "==> $t" -ForegroundColor Cyan }
function Fail($t) { Write-Host "xx $t" -ForegroundColor Red; exit 1 }
function Invoke-Git { & git -C $Repo @args; if ($LASTEXITCODE) { throw "git $args failed" } }

& git -C $Repo rev-parse --git-dir *> $null
if ($LASTEXITCODE) { Fail "$Repo is not a git clone; reinstall from a clone (see README)." }
if (-not (Test-Path (Join-Path $Dest 'bluestream.exe'))) { Fail "bluestream is not installed in $Dest. Run scripts\install.ps1 first." }

# ---- 1. pull ------------------------------------------------------------------
if (-not $Resumed) {
  $branch = Invoke-Git rev-parse --abbrev-ref HEAD
  $upstream = & git -C $Repo rev-parse --abbrev-ref --symbolic-full-name '@{u}' 2>$null
  if ($LASTEXITCODE -or -not $upstream) { $upstream = "origin/$branch" }
  Say "Checking $upstream for updates..."
  Invoke-Git fetch --quiet ($upstream -split '/')[0]
  $old = Invoke-Git rev-parse HEAD
  $behind = [int](Invoke-Git rev-list --count "HEAD..$upstream")
  if ($behind -eq 0) {
    Say "The code is up to date ($(Invoke-Git log -1 --format='%h %s' HEAD))."
  } else {
    Say "$behind new change(s):"
    Invoke-Git log --format='    %h %s' "HEAD..$upstream" | Write-Host
  }
  if ($Check) { return }

  if ($behind -gt 0) {
    $dirty = Invoke-Git status --porcelain --untracked-files=no
    if ($dirty) {
      $dirty | Write-Host
      Fail 'You changed the files above in this clone. Commit or undo them (git stash), then run this again.'
    }
    & git -C $Repo merge --ff-only --quiet $upstream
    if ($LASTEXITCODE) { Fail "Can't fast-forward to $upstream (this clone has its own commits). Rebase or reset it first." }
    $new = Invoke-Git rev-parse HEAD
    Say "Pulled $($old.Substring(0,7)) -> $($new.Substring(0,7))"
    # Continue with the new version of this script, in case it changed.
    & git -C $Repo diff --quiet $old $new -- scripts/update.ps1
    if ($LASTEXITCODE) {
      & powershell -NoProfile -ExecutionPolicy Bypass -File $PSCommandPath -Resumed -NoRestart:$NoRestart
      exit $LASTEXITCODE
    }
  }
}

# ---- 2. build (incremental) ---------------------------------------------------
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User') + ";$env:USERPROFILE\.cargo\bin"
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Fail 'cargo is not on PATH (install Rust from https://rustup.rs).' }
$release = Join-Path $Repo 'target\release'
if (Test-Path $release) { Say 'Building - only what changed is recompiled...' }
else { Say 'No previous build in this clone, so this build compiles everything once...' }
Push-Location $Repo
try { cargo build --release -p bluestream; if ($LASTEXITCODE) { Fail 'cargo build failed (see above). The installed app was not changed.' } } finally { Pop-Location }

# ---- 3. remove build files nothing uses any more --------------------------------
# A dependency's build files record its source folder (...\registry\src\<index>\<name>-<version>\).
# If that <name>-<version> is no longer in Cargo.lock, its files are leftovers from an older version.
$lockSet = @{}
$name = $null
foreach ($line in Get-Content (Join-Path $Repo 'Cargo.lock')) {
  if ($line -match '^name = "(.+)"') { $name = $Matches[1] }
  elseif ($line -match '^version = "(.+)"' -and $name) { $lockSet["$name-$($Matches[1])"] = $true }
}
$deps = Join-Path $release 'deps'
$removed = 0; $freed = 0
if (Test-Path $deps) {
  foreach ($d in Get-ChildItem $deps -Filter '*.d') {
    $head = [IO.File]::ReadAllText($d.FullName)
    if ($head.Length -gt 4096) { $head = $head.Substring(0, 4096) }
    if ($head -notmatch 'registry[/\\]src[/\\][^/\\]+[/\\]([^/\\]+)') { continue }
    if ($lockSet.ContainsKey($Matches[1])) { continue }
    $stem = $d.BaseName
    $hash = $stem.Substring($stem.LastIndexOf('-') + 1)
    $stale = @(Get-ChildItem $deps -Filter "$stem.*") + @(Get-ChildItem $deps -Filter "lib$stem.*") +
      @(Get-ChildItem (Join-Path $release '.fingerprint') -Filter "*-$hash" -ErrorAction SilentlyContinue) +
      @(Get-ChildItem (Join-Path $release 'build') -Filter "*-$hash" -ErrorAction SilentlyContinue)
    foreach ($f in $stale) {
      $freed += (Get-ChildItem $f.FullName -Recurse -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum + 0
      Remove-Item $f.FullName -Recurse -Force -ErrorAction SilentlyContinue
    }
    $removed++
  }
}
if ($removed) { Say ("Removed build files of $removed dependency version(s) no longer used ({0:N0} MB)." -f ($freed / 1MB)) }

# ---- 4. install only if the binaries changed -------------------------------------
$changed = @('bluestream.exe', 'bluestream-cli.exe') | Where-Object {
  $installed = Join-Path $Dest $_
  -not (Test-Path $installed) -or (Get-FileHash (Join-Path $release $_)).Hash -ne (Get-FileHash $installed).Hash
}
if (-not $changed) {
  Say 'The installed app is already this version; nothing to replace.'
} else {
  $wasRunning = [bool](Get-Process bluestream -ErrorAction SilentlyContinue)
  if ($NoRestart -and $wasRunning) {
    # A running .exe can't be overwritten, but it can be renamed out of the way.
    foreach ($f in $changed) {
      $p = Join-Path $Dest $f
      Remove-Item "$p.old" -Force -ErrorAction SilentlyContinue
      if (Test-Path $p) { Rename-Item $p "$f.old" }
      Copy-Item (Join-Path $release $f) $p
    }
    Write-Warning 'Not restarted: the new version starts the next time bluestream starts.'
  } else {
    Get-Process bluestream -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 500
    foreach ($f in $changed) { Copy-Item (Join-Path $release $f) (Join-Path $Dest $f) -Force }
    Get-ChildItem $Dest -Filter '*.old' | Remove-Item -Force -ErrorAction SilentlyContinue
    if ($wasRunning) {
      Start-Process (Join-Path $Dest 'bluestream.exe') -ArgumentList '--background'
      $cli = Join-Path $Dest 'bluestream-cli.exe'
      for ($i = 0; $i -lt 30; $i++) { & $cli status *> $null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 300 }
      Say 'Restarted bluestream (it is in the tray).'
    }
  }
  Say "Updated $($changed -join ', ') in $Dest"
}

# ---- 5. refresh the agent skills wherever you installed them --------------------
# (bluestream-cli setup-agent puts them in these folders; a --skills-dir folder is yours to update.)
foreach ($root in '.agents\skills', '.claude\skills', '.gemini\config\skills') {
  foreach ($s in 'bluestream', 'bluestream-interviewee') {
    $dst = Join-Path $env:USERPROFILE "$root\$s\SKILL.md"
    $src = Join-Path $Repo "skills\$s\SKILL.md"
    if ((Test-Path $dst) -and (Get-FileHash $src).Hash -ne (Get-FileHash $dst).Hash) {
      Copy-Item $src $dst -Force; Say "Updated the $s skill in ~\$root"
    }
  }
}
Say "Done: $(Invoke-Git log -1 --format='%h %s' HEAD)"
