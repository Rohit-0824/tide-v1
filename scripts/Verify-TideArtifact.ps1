<#
.SYNOPSIS
    Verifies a downloaded Tide Windows release candidate package without installing or executing it.
.DESCRIPTION
    Checks outer package ZIP SHA-256 (if provided or present), unpacks if needed,
    validates SHA256SUMS.txt line-by-line, validates payload-manifest.json (schema 1,
    SIMULATION_ONLY, exact 5 files), verifies Install-Tide.ps1 binds the exact
    payload-manifest.json digest, and reports Authenticode signature status honestly
    (UNSIGNED_CANDIDATE is expected until owner-side signing occurs).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$CandidateDir,
    [string]$ExpectedZipSha256 = ''
)

$ErrorActionPreference = 'Stop'

function Get-Sha256Lower([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$resolved = [IO.Path]::GetFullPath($CandidateDir)
if (-not (Test-Path -LiteralPath $resolved -PathType Container)) {
    throw "Candidate directory not found: $resolved"
}

$zipFiles = @(Get-ChildItem -LiteralPath $resolved -Filter 'Tide-*.zip' -File -ErrorAction SilentlyContinue)
$zipResult = $null
if ($zipFiles.Count -eq 1) {
    $zipPath = $zipFiles[0].FullName
    $actualZipSha = Get-Sha256Lower $zipPath
    $zipOk = $true
    if (-not [string]::IsNullOrWhiteSpace($ExpectedZipSha256)) {
        $zipOk = ($actualZipSha -ceq $ExpectedZipSha256.Trim().ToLowerInvariant())
    }
    $zipResult = [pscustomobject]@{
        file = $zipFiles[0].Name
        bytes = [long]$zipFiles[0].Length
        sha256 = $actualZipSha
        expected_sha256 = if ([string]::IsNullOrWhiteSpace($ExpectedZipSha256)) { $null } else { $ExpectedZipSha256.Trim().ToLowerInvariant() }
        matches_expected = $zipOk
    }
}

$unpackedDir = Join-Path $resolved 'unpacked'
if (-not (Test-Path -LiteralPath $unpackedDir -PathType Container)) {
    if (Test-Path -LiteralPath (Join-Path $resolved 'payload-manifest.json') -PathType Leaf) {
        $unpackedDir = $resolved
    } else {
        throw "Could not find unpacked candidate files in $resolved or $unpackedDir."
    }
}

$sumsPath = Join-Path $unpackedDir 'SHA256SUMS.txt'
if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) {
    throw "Missing SHA256SUMS.txt in $unpackedDir"
}

$sumChecks = @()
$sumsPassed = 0
$sumsFailed = 0
foreach ($rawLine in (Get-Content -LiteralPath $sumsPath)) {
    $line = $rawLine.Trim()
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    if ($line -notmatch '^([a-fA-F0-9]{64})\s+\*?(.+)$') {
        $sumsFailed++
        $sumChecks += [pscustomobject]@{ file = $line; ok = $false; reason = 'invalid_format' }
        continue
    }
    $expected = $Matches[1].ToLowerInvariant()
    $name = $Matches[2].Trim()
    $filePath = Join-Path $unpackedDir $name
    if (-not (Test-Path -LiteralPath $filePath -PathType Leaf)) {
        $sumsFailed++
        $sumChecks += [pscustomobject]@{ file = $name; ok = $false; reason = 'missing_file' }
        continue
    }
    $actual = Get-Sha256Lower $filePath
    if ($actual -ceq $expected) {
        $sumsPassed++
        $sumChecks += [pscustomobject]@{ file = $name; ok = $true; sha256 = $actual }
    } else {
        $sumsFailed++
        $sumChecks += [pscustomobject]@{ file = $name; ok = $false; reason = 'sha256_mismatch'; expected = $expected; actual = $actual }
    }
}

$manifestPath = Join-Path $unpackedDir 'payload-manifest.json'
$manifestSha = Get-Sha256Lower $manifestPath
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
$expectedPayloadFiles = @('desktop-ui.exe', 'hft-app.exe', 'Cargo.lock', 'operator-guide.md', 'test-log.txt')
$manifestEntries = @($manifest.files)
$manifestValid = (
    $manifest.schema -eq 1 -and
    $manifest.classification -ceq 'SIMULATION_ONLY' -and
    $manifestEntries.Count -eq $expectedPayloadFiles.Count
)
$manifestErrors = @()
if (-not $manifestValid) {
    $manifestErrors += 'Header or file count mismatch in payload-manifest.json'
}
foreach ($reqName in $expectedPayloadFiles) {
    $match = @($manifestEntries | Where-Object { $_.name -ceq $reqName })
    if ($match.Count -ne 1) {
        $manifestValid = $false
        $manifestErrors += "Missing or duplicate manifest entry: $reqName"
        continue
    }
    $fp = Join-Path $unpackedDir $reqName
    if (-not (Test-Path -LiteralPath $fp -PathType Leaf) -or (Get-Sha256Lower $fp) -cne ([string]$match[0].sha256).ToLowerInvariant()) {
        $manifestValid = $false
        $manifestErrors += "Manifest hash mismatch for $reqName"
    }
}

$installerPath = Join-Path $unpackedDir 'Install-Tide.ps1'
$boundHash = $null
$installerBound = $false
$installerAuthStatus = 'MISSING'
if (Test-Path -LiteralPath $installerPath -PathType Leaf) {
    $instText = Get-Content -LiteralPath $installerPath -Raw
    if ($instText -match "\`$ExpectedManifestSha256\s*=\s*'([a-fA-F0-9]{64})'") {
        $boundHash = $Matches[1].ToLowerInvariant()
        $installerBound = ($boundHash -ceq $manifestSha)
    }
    $sig = Get-AuthenticodeSignature -LiteralPath $installerPath
    $installerAuthStatus = [string]$sig.Status
}

$desktopExePath = Join-Path $unpackedDir 'desktop-ui.exe'
$desktopAuthStatus = if (Test-Path -LiteralPath $desktopExePath -PathType Leaf) {
    [string](Get-AuthenticodeSignature -LiteralPath $desktopExePath).Status
} else {
    'MISSING'
}

$zipFailed = ($null -ne $zipResult -and -not $zipResult.matches_expected)
$allOk = (-not $zipFailed) -and ($sumsFailed -eq 0) -and $manifestValid -and $installerBound -and ($sumsPassed -gt 0)

[pscustomobject]@{
    status = if ($allOk) { 'CHECKSUMS_VERIFIED' } else { 'VERIFICATION_FAILED' }
    classification = [string]$manifest.classification
    release_state = if ($installerAuthStatus -ceq 'Valid' -and $desktopAuthStatus -ceq 'Valid') { 'SIGNED_CANDIDATE' } else { 'UNSIGNED_CANDIDATE' }
    version = [string]$manifest.version
    revision = [string]$manifest.revision
    candidate_dir = $resolved
    outer_zip = $zipResult
    sha256sums_passed = $sumsPassed
    sha256sums_failed = $sumsFailed
    sha256sums_total = $sumsPassed + $sumsFailed
    payload_manifest_sha256 = $manifestSha
    payload_manifest_valid = $manifestValid
    payload_manifest_errors = $manifestErrors
    installer_bound_manifest_sha256 = $boundHash
    installer_manifest_bound = $installerBound
    authenticode_status = [pscustomobject]@{
        install_script = $installerAuthStatus
        desktop_ui_exe = $desktopAuthStatus
    }
    checks = $sumChecks
} | ConvertTo-Json -Depth 6

if (-not $allOk) { exit 2 }
exit 0
