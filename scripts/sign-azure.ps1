# Sign one or more Windows binaries (.exe / .dll) via Azure Trusted Signing (Neonex AB)
param(
    [Parameter(Mandatory = $true, Position = 0, ValueFromRemainingArguments = $true)]
    [string[]]$Files,
    [string]$Endpoint = "https://neu.codesigning.azure.net/",
    [string]$AccountName = "grasberg-office-signing",
    [string]$ProfileName = "grasberg-office",
    [string]$TimestampUrl = "http://timestamp.acs.microsoft.com"
)

$ErrorActionPreference = "Stop"

# Locate signtool.exe
$signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $signtool) {
    $signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
}
if (-not $signtool) { throw "signtool.exe not found. Install Windows 10/11 SDK Signing Tools." }

# Locate Azure.CodeSigning.Dlib.dll
$dlib = Get-ChildItem (Join-Path $env:LOCALAPPDATA "Microsoft\MicrosoftArtifactSigningClientTools") -Filter "Azure.CodeSigning.Dlib.dll" -Recurse -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match "x64" } | Select-Object -First 1 -ExpandProperty FullName
if (-not $dlib) { throw "Azure.CodeSigning.Dlib.dll not found under $env:LOCALAPPDATA\Microsoft\MicrosoftArtifactSigningClientTools." }

# Prepare temporary directory for metadata.json and optional az.cmd shim
$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("glide-sign-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

$origPath = $env:PATH
try {
    # Ensure `az` is discoverable by AzureCliCredential inside Azure.CodeSigning.Dlib.dll
    if (-not (Get-Command az -ErrorAction SilentlyContinue)) {
        $uvx = Get-Command uvx -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
        if (-not $uvx -and (Test-Path "$env:USERPROFILE\.local\bin\uvx.exe")) {
            $uvx = "$env:USERPROFILE\.local\bin\uvx.exe"
        }
        if ($uvx) {
            $azShim = Join-Path $tmpDir "az.cmd"
            Set-Content -Path $azShim -Value "@echo off`r`n`"$uvx`" --python 3.12 --from azure-cli az %*" -Encoding ASCII
            $env:PATH = "$tmpDir;$env:PATH"
        }
    }

    $metaPath = Join-Path $tmpDir "metadata.json"
    $meta = [ordered]@{
        Endpoint               = $Endpoint
        CodeSigningAccountName = $AccountName
        CertificateProfileName = $ProfileName
        ExcludeCredentials     = @(
            "ManagedIdentityCredential",
            "WorkloadIdentityCredential",
            "SharedTokenCacheCredential",
            "VisualStudioCredential",
            "VisualStudioCodeCredential",
            "AzurePowerShellCredential",
            "AzureDeveloperCliCredential",
            "InteractiveBrowserCredential"
        )
    } | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($metaPath, $meta, (New-Object System.Text.UTF8Encoding($false)))

    $resolved = @()
    foreach ($f in $Files) {
        if (-not (Test-Path -LiteralPath $f)) { throw "File to sign not found: $f" }
        $resolved += (Resolve-Path -LiteralPath $f).Path
    }

    Write-Host "Signing $($resolved.Count) file(s) via Azure Trusted Signing ($AccountName / $ProfileName)..." -ForegroundColor Cyan
    & $signtool sign /v /fd SHA256 /tr $TimestampUrl /td SHA256 /dlib $dlib /dmdf $metaPath @resolved
    if ($LASTEXITCODE -ne 0) {
        throw "signtool exited with code $LASTEXITCODE"
    }

    foreach ($f in $resolved) {
        $sig = Get-AuthenticodeSignature -LiteralPath $f
        if ($sig.Status -ne "Valid") {
            throw "Signature verification failed for ${f}: $($sig.Status) ($($sig.StatusMessage))"
        }
        Write-Host ("  [OK] " + [System.IO.Path]::GetFileName($f) + " -> " + $sig.SignerCertificate.Subject) -ForegroundColor Green
    }
} finally {
    $env:PATH = $origPath
    Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
}
