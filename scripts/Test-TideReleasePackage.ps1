[CmdletBinding()]
param(
    [string]$ProjectRoot = (Split-Path -Parent $PSScriptRoot),
    [string]$Output = '',
    [switch]$KeepFixture
)

$ErrorActionPreference = 'Stop'
$ProjectRoot = [IO.Path]::GetFullPath($ProjectRoot)
$templatePath = Join-Path $ProjectRoot 'scripts\release\Install-Tide.ps1.in'
if (-not (Test-Path -LiteralPath $templatePath -PathType Leaf)) {
    throw "Installer template not found: $templatePath"
}

$templateText = [IO.File]::ReadAllText($templatePath)
$defStart = $templateText.IndexOf('function Get-TideSha256')
$defEnd = $templateText.IndexOf('# A trusted Authenticode signature', $defStart)
if ($defStart -lt 0 -or $defEnd -le $defStart) {
    throw 'Could not extract installer helper functions from Install-Tide.ps1.in.'
}
$definitions = $templateText.Substring($defStart, $defEnd - $defStart)

$fixtureRoot = Join-Path ([IO.Path]::GetTempPath()) ("tide-release-pkg-test-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $fixtureRoot | Out-Null
$definitionsPath = Join-Path $fixtureRoot 'InstallerHelpers.ps1'
[IO.File]::WriteAllText($definitionsPath, $definitions, [Text.UTF8Encoding]::new($false))
. $definitionsPath

$results = @()
function Add-Result([string]$Name, [bool]$Passed, [string]$Detail) {
    $script:results += [ordered]@{
        name = $Name
        passed = $Passed
        detail = $Detail
    }
    $status = if ($Passed) { 'PASS' } else { 'FAIL' }
    Write-Output "[$status] $Name - $Detail"
}

function New-FakePackage([string]$Dir, [string]$Version) {
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    $utf8 = [Text.UTF8Encoding]::new($false)
    $names = @('desktop-ui.exe', 'hft-app.exe', 'Cargo.lock', 'operator-guide.md', 'test-log.txt')
    $entries = @()
    foreach ($n in $names) {
        $p = Join-Path $Dir $n
        [IO.File]::WriteAllText($p, "fixture-$Version-$n", $utf8)
        $entries += [ordered]@{ name = $n; sha256 = (Get-TideSha256 $p) }
    }
    $manifest = [ordered]@{
        schema = 1
        version = $Version
        classification = 'SIMULATION_ONLY'
        revision = 'fixture'
        files = $entries
    }
    $manifestPath = Join-Path $Dir 'payload-manifest.json'
    [IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 5), $utf8)
    return (Get-TideSha256 $manifestPath)
}

try {
    # 1. Clean install staging + shortcut creation
    $pkg1 = Join-Path $fixtureRoot 'pkg-1.0.0'
    $hash1 = New-FakePackage $pkg1 '1.0.0'
    $installRoot = Join-Path $fixtureRoot 'LocalAppData\Programs\Tide'
    $programsDir = Join-Path $fixtureRoot 'Programs'
    $dataDir = Join-Path $fixtureRoot 'AppData\Tide'
    New-Item -ItemType Directory -Force -Path $programsDir | Out-Null

    $dest1 = Install-TidePayload $pkg1 $installRoot $hash1
    $lnk = Enable-TideFirstInstall $dest1 $programsDir $dataDir
    $ok1 = (Test-Path -LiteralPath (Join-Path $dest1 'desktop-ui.exe')) -and (Test-Path -LiteralPath $lnk)
    Add-Result 'clean_install_and_shortcut' $ok1 "dest=$dest1 shortcut=$lnk"

    # 2. Manifest tamper rejection
    $tamperManifestDir = Join-Path $fixtureRoot 'pkg-tamper-manifest'
    $hashTamper = New-FakePackage $tamperManifestDir '1.0.0'
    [IO.File]::AppendAllText((Join-Path $tamperManifestDir 'payload-manifest.json'), ' ')
    $threwManifest = $false
    try { $null = Read-TidePayload $tamperManifestDir $hashTamper } catch { $threwManifest = $true }
    Add-Result 'manifest_tamper_rejected' $threwManifest 'Read-TidePayload rejected modified manifest'

    # 3. Artifact tamper rejection
    $tamperBinDir = Join-Path $fixtureRoot 'pkg-tamper-bin'
    $hashBin = New-FakePackage $tamperBinDir '1.0.0'
    [IO.File]::WriteAllText((Join-Path $tamperBinDir 'desktop-ui.exe'), 'tampered-bytes')
    $threwBin = $false
    try { $null = Read-TidePayload $tamperBinDir $hashBin } catch { $threwBin = $true }
    Add-Result 'artifact_tamper_rejected' $threwBin 'Read-TidePayload rejected modified binary'

    # 4. Existing version refusal (never overwrite)
    $threwOverwrite = $false
    try { $null = Install-TidePayload $pkg1 $installRoot $hash1 } catch { $threwOverwrite = $true }
    Add-Result 'existing_version_refused' $threwOverwrite 'Install-TidePayload refused existing 1.0.0'

    # 5. Existing shortcut/data refusal on first install
    $threwExisting = $false
    try { $null = Enable-TideFirstInstall $dest1 $programsDir $dataDir } catch { $threwExisting = $true }
    Add-Result 'existing_install_refused' $threwExisting 'Enable-TideFirstInstall refused existing shortcut'

    # 6. Staged upgrade + rollback preservation
    $pkg2 = Join-Path $fixtureRoot 'pkg-1.0.1'
    $hash2 = New-FakePackage $pkg2 '1.0.1'
    $dest2 = Install-TidePayload $pkg2 $installRoot $hash2
    $okUpgrade = (Test-Path -LiteralPath $dest2) -and (Test-Path -LiteralPath $dest1)
    Add-Result 'staged_upgrade_preserves_rollback' $okUpgrade "v1=$dest1 v2=$dest2"

    # 7. Authenticode signature gate present in template
    $hasSigGate = $templateText.Contains('Get-AuthenticodeSignature') -and $templateText.Contains("Status -ne 'Valid'")
    Add-Result 'authenticode_gate_present' $hasSigGate 'Install-Tide.ps1.in enforces Valid signature'

    $passed = @($results | Where-Object { $_.passed }).Count
    $total = $results.Count
    $summary = [ordered]@{
        total = $total
        passed = $passed
        failed = ($total - $passed)
        results = $results
    }
    if ($Output) {
        [IO.File]::WriteAllText($Output, ($summary | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
    }
    Write-Output "SUMMARY: $passed/$total passed"
    if ($passed -ne $total) { exit 1 }
} finally {
    if (-not $KeepFixture -and (Test-Path -LiteralPath $fixtureRoot)) {
        Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

