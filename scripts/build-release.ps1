# Pure-Rust Glide release packager & optional Azure Trusted Signing (Zero Electron / Zero Node.js)
param(
    [switch]$Sign
)

$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$RustDir = Join-Path $Root "rust"
$Version = (Select-String -Path (Join-Path $RustDir "glide-app\Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches.Groups[1].Value

Write-Host "Building Glide v$Version (pure Rust release)..." -ForegroundColor Cyan
Push-Location $RustDir
try {
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }
    cargo build --release --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
} finally {
    Pop-Location
}

$DistRoot = Join-Path $Root "dist"
$OutDir = Join-Path $DistRoot "Glide-$Version-win-x64"
if (Test-Path $OutDir) { Remove-Item -Recurse -Force $OutDir }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# Copy pure-Rust binaries
Copy-Item (Join-Path $RustDir "target\release\Glide.exe") (Join-Path $OutDir "Glide.exe") -Force
Copy-Item (Join-Path $RustDir "target\release\glide-uia.exe") (Join-Path $OutDir "glide-uia.exe") -Force
Copy-Item (Join-Path $Root "LICENSE") (Join-Path $OutDir "LICENSE") -Force

# Bundle the isolated local speech server (whisper-server) if present in vendor/
$WhisperSrc = Join-Path $Root "vendor\whisper\win-x64"
if (Test-Path $WhisperSrc) {
    $WhisperDst = Join-Path $OutDir "whisper"
    New-Item -ItemType Directory -Force -Path $WhisperDst | Out-Null
    Copy-Item (Join-Path $WhisperSrc "*") $WhisperDst -Recurse -Force
}

# The uninstaller removes files by name, so every shipped file must be on its list
$Nsi = Get-Content (Join-Path $PSScriptRoot "glide-installer.nsi") -Raw
foreach ($file in Get-ChildItem $OutDir -Recurse -File -Force) {
    $rel = $file.FullName.Substring($OutDir.Length + 1)
    if (-not $Nsi.Contains('Delete "$INSTDIR\' + $rel + '"')) { throw "The uninstaller doesn't remove $rel. Add it to glide-installer.nsi." }
}

$SignScript = Join-Path $PSScriptRoot "sign-azure.ps1"

# Sign all shipped executables BEFORE creating ZIP & NSIS installer
if ($Sign) {
    $toSign = @(Get-ChildItem -Path $OutDir -Filter "*.exe" -Recurse -File | Select-Object -ExpandProperty FullName)
    & $SignScript @toSign
}

# Build NSIS Setup.exe installer if makensis is available
$MakeNsis = Get-Command makensis.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $MakeNsis) {
    foreach ($cand in @(
        "C:\Program Files (x86)\NSIS\makensis.exe",
        "C:\Program Files\NSIS\makensis.exe"
    )) {
        if (Test-Path $cand) { $MakeNsis = $cand; break }
    }
}
if (-not $MakeNsis) {
    $MakeNsis = Get-ChildItem "$env:LOCALAPPDATA\electron-builder\Cache\nsis\*\makensis.exe" -ErrorAction SilentlyContinue |
        Select-Object -First 1 -ExpandProperty FullName
}

$SetupPath = Join-Path $DistRoot "Glide-$Version-win-x64-Setup.exe"
if (Test-Path $SetupPath) { Remove-Item -Force $SetupPath }

if ($MakeNsis) {
    Write-Host "Building Windows installer ($SetupPath) with NSIS..." -ForegroundColor Cyan
    $nsiPath = Join-Path $PSScriptRoot "glide-installer.nsi"
    $iconPath = Join-Path $Root "assets\icon.ico"
    $uninstTmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("glide-uninst-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $uninstTmpDir | Out-Null
    try {
        $nsisArgs = @(
            "/DAPP_VERSION=$Version",
            "/DSOURCE_DIR=$OutDir",
            "/DOUT_FILE=$SetupPath",
            "/DICON_FILE=$iconPath"
        )
        if ($Sign) {
            # Pass 1: generate Uninstall Glide.exe and sign it before embedding in Setup.exe
            $genExe = Join-Path $uninstTmpDir "gen-uninst.exe"
            $uninstExe = Join-Path $uninstTmpDir "Uninstall Glide.exe"
            & $MakeNsis "/DGENERATE_UNINST" "/DAPP_VERSION=$Version" "/DICON_FILE=$iconPath" "/DOUT_FILE=$genExe" "/DUNINST_OUT=$uninstExe" $nsiPath
            if ($LASTEXITCODE -ne 0) { throw "NSIS pass 1 (uninstaller) failed with code $LASTEXITCODE" }
            $gp = Start-Process -FilePath $genExe -PassThru -Wait
            if (-not (Test-Path -LiteralPath $uninstExe)) { throw "Uninstaller generator did not produce Uninstall Glide.exe" }
            & $SignScript $uninstExe
            $nsisArgs += "/DSIGNED_UNINST=$uninstExe"
        }
        $nsisArgs += $nsiPath
        & $MakeNsis @nsisArgs
        if ($LASTEXITCODE -ne 0) { throw "makensis failed with exit code $LASTEXITCODE" }

        if ($Sign) {
            & $SignScript $SetupPath
        }
    } finally {
        Remove-Item -Recurse -Force $uninstTmpDir -ErrorAction SilentlyContinue
    }
} else {
    Write-Host "NSIS (makensis.exe) not found — skipping Setup.exe creation." -ForegroundColor Yellow
}

# Create portable ZIP archive (containing the signed binaries)
$ZipPath = Join-Path $DistRoot "Glide-$Version-win-x64.zip"
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
Compress-Archive -Path (Join-Path $OutDir "*") -DestinationPath $ZipPath -CompressionLevel Optimal

# Write SHA256SUMS
$ShaLines = @()
if (Test-Path $SetupPath) {
    $ShaLines += ((Get-FileHash $SetupPath -Algorithm SHA256).Hash.ToLower() + "  Glide-$Version-win-x64-Setup.exe")
}
$ShaLines += ((Get-FileHash $ZipPath -Algorithm SHA256).Hash.ToLower() + "  Glide-$Version-win-x64.zip")
$ShaLines += ((Get-FileHash (Join-Path $OutDir "Glide.exe") -Algorithm SHA256).Hash.ToLower() + "  Glide-$Version-win-x64/Glide.exe")
$ShaLines += ((Get-FileHash (Join-Path $OutDir "glide-uia.exe") -Algorithm SHA256).Hash.ToLower() + "  Glide-$Version-win-x64/glide-uia.exe")
Set-Content -Path (Join-Path $DistRoot "SHA256SUMS") -Value $ShaLines -Encoding ASCII

Write-Host "Packaged pure-Rust Glide v$Version -> $OutDir" -ForegroundColor Green
