# Reproducible release build & portable packaging script for LiveWallpaper (Windows 11 x64).
# Requires no admin rights; installs nothing globally.
# Expects:
#   - rustup toolchain: stable-x86_64-pc-windows-gnullvm
#   - llvm-mingw-20261215-ucrt-x86_64 under %LOCALAPPDATA%\LiveWallpaperBuild\llvm-mingw (or on PATH)
#   - third_party\ffmpeg (pinned BtbN autobuild-2026-12-20-12-53, ffmpeg-n8.1.4-43-gfc652537fd-win64-lgpl-shared-8.1)

param(
    [switch]$SkipZip
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$cargoBin = "$env:USERPROFILE\.cargo\bin"
$mingwBin = "$env:LOCALAPPDATA\LiveWallpaperBuild\llvm-mingw\bin"
if (Test-Path $mingwBin) {
    $env:PATH = "$cargoBin;$mingwBin;$env:PATH"
    $env:CC = "$mingwBin\clang.exe"
    $env:AR = "$mingwBin\llvm-ar.exe"
} else {
    $env:PATH = "$cargoBin;$env:PATH"
}

$ffDir = Join-Path $repoRoot "third_party\ffmpeg"
if (-not (Test-Path (Join-Path $ffDir "bin\avcodec-62.dll"))) {
    throw "Missing third_party\ffmpeg. Expected pinned BtbN LGPL-shared 8.1.4 build."
}

Write-Host "Building LiveWallpaper (release, x86_64-pc-windows-gnullvm)..."
$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
& cargo build --release --locked
$buildExit = $LASTEXITCODE
$ErrorActionPreference = $prevEap
if ($buildExit -ne 0) {
    throw "Cargo release build failed with exit code $buildExit."
}

$distDir = Join-Path $repoRoot "dist"
if (Test-Path $distDir) { Remove-Item $distDir -Recurse -Force }
New-Item -ItemType Directory -Force -Path $distDir | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $distDir "licenses") | Out-Null

# Copy main executable
Copy-Item "target\release\LiveWallpaper.exe" (Join-Path $distDir "LiveWallpaper.exe") -Force

# Copy FFmpeg LGPL runtime DLLs + ffmpeg.exe (for cancellable cached conversion)
$dlls = @(
    "avcodec-62.dll",
    "avformat-62.dll",
    "avutil-60.dll",
    "swscale-9.dll",
    "swresample-6.dll",
    "avfilter-11.dll",
    "avdevice-62.dll",
    "ffmpeg.exe"
)
foreach ($f in $dlls) {
    $src = Join-Path $ffDir "bin\$f"
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $distDir $f) -Force
    }
}

# Copy license files & docs
Copy-Item (Join-Path $ffDir "LICENSE.txt") (Join-Path $distDir "licenses\FFMPEG-LICENSE.txt") -Force
if (Test-Path "THIRD_PARTY_NOTICES.md") {
    Copy-Item "THIRD_PARTY_NOTICES.md" (Join-Path $distDir "THIRD_PARTY_NOTICES.md") -Force
}
if (Test-Path "README.md") {
    Copy-Item "README.md" (Join-Path $distDir "README.md") -Force
}

if (-not $SkipZip) {
    $zipPath = Join-Path $distDir "Driftframe-win64-portable.zip"
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    Write-Host "Creating portable ZIP: $zipPath"
    $items = Get-ChildItem $distDir | Where-Object { $_.Name -ne "Driftframe-win64-portable.zip" -and $_.Name -ne "Driftframe-Setup.exe" }
    Compress-Archive -Path $items.FullName -DestinationPath $zipPath -CompressionLevel Optimal
    Write-Host "Portable ZIP ready: $zipPath ($(([math]::Round((Get-Item $zipPath).Length / 1MB, 2))) MB)"

    # Build standalone self-extracting installer: dist\Driftframe-Setup.exe
    Write-Host "Building standalone installer (Driftframe-Setup.exe)..."
    Push-Location (Join-Path $repoRoot "installer")
    $prevEap2 = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    if (Test-Path "Cargo.lock") {
        & cargo build --release --locked
    } else {
        & cargo build --release
    }
    $instExit = $LASTEXITCODE
    $ErrorActionPreference = $prevEap2
    Pop-Location
    if ($instExit -ne 0) {
        throw "Installer build failed with exit code $instExit."
    }

    $stubExe = Join-Path $repoRoot "installer\target\release\Driftframe-Setup.exe"
    $setupExe = Join-Path $distDir "Driftframe-Setup.exe"
    $stubBytes = [System.IO.File]::ReadAllBytes($stubExe)
    $zipBytes = [System.IO.File]::ReadAllBytes($zipPath)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $digest = $sha.ComputeHash($zipBytes)
    $sha.Dispose()
    $lenBytes = [System.BitConverter]::GetBytes([uint64]$zipBytes.Length)
    $magicBytes = [System.Text.Encoding]::ASCII.GetBytes("DFSFX001")

    $fs = [System.IO.File]::Create($setupExe)
    try {
        $fs.Write($stubBytes, 0, $stubBytes.Length)
        $fs.Write($zipBytes, 0, $zipBytes.Length)
        $fs.Write($digest, 0, $digest.Length)
        $fs.Write($lenBytes, 0, $lenBytes.Length)
        $fs.Write($magicBytes, 0, $magicBytes.Length)
    } finally {
        $fs.Close()
    }
    Write-Host "Standalone installer ready: $setupExe ($(([math]::Round((Get-Item $setupExe).Length / 1MB, 2))) MB)"
}

Write-Host "Staged artifacts in $distDir :"
Get-ChildItem $distDir | Select-Object Name, @{n='MB';e={[math]::Round($_.Length/1MB,2)}} | Format-Table -AutoSize
