<#
.SYNOPSIS
    Build Ketab's Windows release executable without build-machine paths.

.DESCRIPTION
    Rust embeds panic-location paths for the standard library, cargo
    dependencies and generated bindings. A plain release build can therefore
    contain the maintainer's home directory and checkout path. This wrapper
    remaps both prefixes to neutral names before invoking Cargo, then copies the
    executable to a versioned, release-ready filename.

    The remapping is derived from the current checkout and USERPROFILE; no
    machine-specific path is stored in the repository or the output.

.EXAMPLE
    pwsh tools/release/build_sanitized.ps1
    pwsh tools/release/build_sanitized.ps1 -OutputDirectory D:\artifacts
#>
param(
    [string]$OutputDirectory = (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) "release-artifacts"),
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path.TrimEnd('\', '/')
$profileRoot = $env:USERPROFILE
if (-not $profileRoot) { throw "USERPROFILE is not set." }
$profileRoot = $profileRoot.TrimEnd('\', '/').Replace('/', '\')
$rootForRustc = $root.Replace('/', '\')

$manifest = Get-Content -LiteralPath (Join-Path $root "Cargo.toml") -Raw
if ($manifest -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "Could not read the package version from Cargo.toml."
}
$version = $Matches[1]

$remaps = @(
    "--remap-path-prefix=$profileRoot=build-home",
    "--remap-path-prefix=$rootForRustc=ketab"
)
$oldRustflags = $env:RUSTFLAGS
$oldLocation = Get-Location
try {
    $env:RUSTFLAGS = (@($oldRustflags) + $remaps | Where-Object { $_ }) -join ' '
    if (-not $SkipBuild) {
        Push-Location -LiteralPath $root
        try {
            cargo build --release --offline
            if ($LASTEXITCODE -ne 0) { throw "cargo build --release --offline failed with exit code $LASTEXITCODE" }
        } finally {
            Pop-Location
        }
    }
    $exe = Join-Path $root "target\release\ketab.exe"
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Release executable not found at $exe" }
    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    $artifact = Join-Path $OutputDirectory "Ketab-$version-windows-x64.exe"
    Copy-Item -LiteralPath $exe -Destination $artifact -Force
    $item = Get-Item -LiteralPath $artifact
    $hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output "Built sanitized release: $artifact"
    Write-Output "Version: $($item.VersionInfo.FileVersion)  Size: $($item.Length) bytes  SHA-256: $hash"
} finally {
    $env:RUSTFLAGS = $oldRustflags
    Set-Location -LiteralPath $oldLocation.Path
}
