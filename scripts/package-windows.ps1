<#
.SYNOPSIS
    Packages Streamo for Windows into dist/:
      - dist/Streamo-<VERSION>-windows-<ARCH>.zip          portable zip (used by self-updater)
      - dist/Streamo-<VERSION>-windows-<ARCH>-setup.exe    NSIS installer (when makensis is installed)
      - *.sha256                                            lowercase SHA-256 checksums

.PARAMETER SkipBuild
    Reuse an existing streamo.exe instead of running `cargo build --release`.
.PARAMETER DryRun
    Allow packaging without STREAMO_TWITCH_CLIENT_ID set.
.PARAMETER BinPath
    Path to streamo.exe (implies -SkipBuild).
.PARAMETER ZipOnly
    Only produce the portable zip.
.PARAMETER InstallerOnly
    Only produce the NSIS installer.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$DryRun,
    [string]$BinPath = "",
    [switch]$ZipOnly,
    [switch]$InstallerOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $Root

if ($BinPath -ne "") {
    $SkipBuild = $true
} else {
    $BinPath = Join-Path $Root "target\release\streamo.exe"
}

$CargoToml = Get-Content (Join-Path $Root "Cargo.toml") -Raw
if ($CargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "Could not parse package version from Cargo.toml"
}
$Version = $Matches[1]

$Arch = switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
    "Arm64" { "arm64" }
    default { "x64" }
}

if (-not $DryRun -and -not $SkipBuild) {
    $hasEnv = -not [string]::IsNullOrWhiteSpace($env:STREAMO_TWITCH_CLIENT_ID)
    $envLocal = Join-Path $Root ".env.local"
    $hasFile = (Test-Path $envLocal) -and ((Get-Content $envLocal -Raw) -match '(?m)^STREAMO_TWITCH_CLIENT_ID=.+')
    if (-not $hasEnv -and -not $hasFile) {
        throw "Missing STREAMO_TWITCH_CLIENT_ID (in environment or .env.local). Pass -DryRun for local test packaging."
    }
}

# Note: release packages intentionally ship the single `streamo.exe` binary; out-of-process
# OBS plugin hosting self-spawns `streamo.exe --obs-host` (`src/main.rs`, `obs-compat/src/client.rs`).
if (-not $SkipBuild) {
    & cargo build --release --bin streamo
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if (-not (Test-Path $BinPath)) {
    throw "Binary not found at $BinPath"
}
$BinFull = (Resolve-Path $BinPath).Path

$DistDir = Join-Path $Root "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

function Write-Sha256File([string]$FilePath) {
    $hash = (Get-FileHash -Path $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $name = Split-Path -Leaf $FilePath
    [System.IO.File]::WriteAllText("$FilePath.sha256", "$hash  $name`n")
}

$BuildZip = -not $InstallerOnly
$BuildInstaller = -not $ZipOnly

if ($BuildZip) {
    $Stage = Join-Path ([System.IO.Path]::GetTempPath()) ("streamo-win-pkg-" + [System.Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $Stage | Out-Null
    try {
        Copy-Item $BinFull (Join-Path $Stage "streamo.exe")
        Copy-Item (Join-Path $Root "LICENSE") $Stage
        Copy-Item (Join-Path $Root "NOTICE.md") $Stage
        Copy-Item (Join-Path $Root "THIRD_PARTY_LICENSES.md") $Stage

        $ZipOut = Join-Path $DistDir "Streamo-$Version-windows-$Arch.zip"
        if (Test-Path $ZipOut) { Remove-Item -Force $ZipOut }
        Compress-Archive -Path (Join-Path $Stage "*") -DestinationPath $ZipOut -CompressionLevel Optimal
        Write-Sha256File $ZipOut
        Write-Host "Zip:       $ZipOut"
    } finally {
        if (Test-Path $Stage) { Remove-Item -Recurse -Force $Stage }
    }
}

if ($BuildInstaller) {
    $Makensis = Get-Command makensis -ErrorAction SilentlyContinue
    if ($null -ne $Makensis) {
        $SetupOut = Join-Path $DistDir "Streamo-$Version-windows-$Arch-setup.exe"
        $Nsi = Join-Path $Root "resources\windows\streamo.nsi"
        & $Makensis.Source `
            "/DVERSION=$Version" `
            "/DARCH=$Arch" `
            "/DBIN_PATH=$BinFull" `
            "/DOUT_FILE=$SetupOut" `
            $Nsi
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        Write-Sha256File $SetupOut
        Write-Host "Installer: $SetupOut"
    } else {
        Write-Warning "makensis (NSIS) not found in PATH; skipping Windows installer (.exe)."
    }
}
