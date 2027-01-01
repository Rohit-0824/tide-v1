<#
.SYNOPSIS
    V6-33 Native Windows acceptance preflight for Tide 0.1.0-rc1 (owner-executable).

.DESCRIPTION
    Guides the owner through every native Windows acceptance gate on an
    UNSIGNED 0.1.0-rc1 candidate. This script does NOT sign, does NOT install
    into a live account, and does NOT modify any Tide data. It writes a
    timestamped acceptance report under reports/master/evidence/ that must be
    preserved alongside the build receipt.

    Mandatory gates (all must pass; any failure = BLOCKED, not VERIFIED):
      N1  Authenticode signature of Install-Tide.ps1 is Valid (owner cert).
      N2  Clean-machine install (no pre-existing Tide data or shortcut).
      N3  Desktop GUI launch, walkthrough of all approved views.
      N4  Replay fixture determinism (same SHA-256 on two runs).
      N5  Win+L lock/unlock: sign-in + explicit Resume required.
      N6  Upgrade via -StageOnly with verified backup; rollback restores.
      N7  No live trading / broker order route in any exercised path.

.PARAMETER PackageRoot
    Directory containing the unsigned candidate (Tide-0.1.0-rc1-windows-x86_64-gnu.zip
    extracted, or the output of New-TideReleasePackage.ps1).

.PARAMETER WorkRoot
    Scratch root for isolated install/test copies. Default: $env:TEMP\tide-v6-33.

.PARAMETER ReportPath
    Optional explicit report JSON path. Default: reports/master/evidence/v6-33-native-acceptance.json

.NOTES
    SIMULATION_ONLY. Live trading remains disabled. Never run against a real
    account or production data directory. Requires an Authenticode-signed
    Install-Tide.ps1 (N1) before any install step.
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PackageRoot,
    [string]$WorkRoot = (Join-Path $env:TEMP 'tide-v6-33'),
    [string]$ReportPath = 'reports/master/evidence/v6-33-native-acceptance.json'
)

$ErrorActionPreference = 'Stop'
$script:Results = New-Object System.Collections.Generic.List[object]
$script:Blocked = $false

function Add-Result {
    param([string]$Gate, [string]$Status, [string]$Evidence, [string]$Notes = '')
    $script:Results.Add([pscustomobject]@{
        gate = $Gate; status = $Status; evidence = $Evidence; notes = $Notes; recorded_at_utc = (Get-Date).ToUniversalTime().ToString('o')
    })
    Write-Host ("[{0}] {1} - {2}" -f $Status.ToUpper(), $Gate, $Evidence) -ForegroundColor $(if ($Status -eq 'PASSED') { 'Green' } elseif ($Status -eq 'BLOCKED') { 'Red' } else { 'Yellow' })
    if ($Status -eq 'BLOCKED') { $script:Blocked = $true }
}

function Get-Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Assert-PlainPath([string]$Path) {
    $absolute = [IO.Path]::GetFullPath($Path)
    $cursor = $absolute
    while ($cursor) {
        if (Test-Path -LiteralPath $cursor) {
            $item = Get-Item -LiteralPath $cursor -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Reparse point in path: $cursor"
            }
        }
        $cursor = [IO.Path]::GetDirectoryName($cursor)
    }
}

try {
    Write-Host "=== V6-33 Native Windows Acceptance Preflight ===" -ForegroundColor Cyan
    Write-Host "PackageRoot : $PackageRoot"
    Write-Host "WorkRoot    : $WorkRoot"
    Write-Host ""

    Assert-PlainPath $PackageRoot
    $payloadVersion = $null
    $payloadRevision = $null
    $payloadManifestSha256 = $null
    $installerSha256 = $null

    # ---- N1: Authenticode signature -------------------------------------
    $installer = Join-Path $PackageRoot 'Install-Tide.ps1'
    if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) {
        Add-Result 'N1_AUTHENTICODE_SIGNATURE' 'BLOCKED' "Install-Tide.ps1 not found at $installer" 'Owner must sign the installer before acceptance.'
    }
    else {
        Assert-PlainPath $installer
        $installerSha256 = Get-Sha256 $installer
        $sig = Get-AuthenticodeSignature -LiteralPath $installer
        $companion = foreach ($name in @('desktop-ui.exe', 'hft-app.exe')) {
            $path = Join-Path $PackageRoot $name
            $status = if (Test-Path -LiteralPath $path -PathType Leaf) {
                [string](Get-AuthenticodeSignature -LiteralPath $path).Status
            } else { 'Missing' }
            "$name=$status"
        }
        if ($sig.Status -eq 'Valid') {
            Add-Result 'N1_AUTHENTICODE_SIGNATURE' 'PASSED' "Valid signature on Install-Tide.ps1 (subject=$($sig.SignerCertificate.Subject), sha256=$installerSha256; companions $($companion -join ', '))" 'Owner must confirm the companion binaries are covered by the approved signing plan.'
        }
        else {
            Add-Result 'N1_AUTHENTICODE_SIGNATURE' 'BLOCKED' "Signature status=$($sig.Status); companions $($companion -join ', ')" 'Owner Authenticode signing is a mandatory pre-condition; unsigned candidates cannot be accepted.'
        }
    }

    # ---- N2: Clean-machine install --------------------------------------
    # Owner-attested gate: script verifies payload manifest hashes and that the
    # manifest is bound to the installer's $ExpectedManifestSha256 literal; the
    # actual clean-machine install is performed manually by the owner and
    # attested separately. N2 stays PENDING until owner attestation.
    $manifest = Join-Path $PackageRoot 'payload-manifest.json'
    Assert-PlainPath $manifest
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        Add-Result 'N2_CLEAN_MACHINE_INSTALL' 'PENDING' "payload-manifest.json not found at $manifest" 'Owner must perform clean-machine install and attest N2.'
    }
    else {
        $m = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
        $expected = @('desktop-ui.exe', 'hft-app.exe', 'Cargo.lock', 'operator-guide.md', 'test-log.txt')
        $ok = @($m.files).Count -eq $expected.Count
        $manifestDigest = Get-Sha256 $manifest
        if ($installerSha256) {
            $installerSource = Get-Content -LiteralPath $installer -Raw
            $binding = [regex]::Match($installerSource, '(?m)^\s*\$ExpectedManifestSha256\s*=\s*''([0-9a-fA-F]{64})''\s*$')
            $ok = $ok -and $binding.Success -and $binding.Groups[1].Value.ToLowerInvariant() -ceq $manifestDigest
        }
        else {
            $ok = $false
        }
        foreach ($name in $expected) {
            $entry = @($m.files | Where-Object { $_.name -ceq $name })
            if ($entry.Count -ne 1) { $ok = $false; break }
            $file = Join-Path $PackageRoot $name
            Assert-PlainPath $file
            if (-not (Test-Path -LiteralPath $file -PathType Leaf) -or (Get-Sha256 $file) -cne $entry[0].sha256) {
                $ok = $false; break
            }
        }
        if ($ok -and $m.schema -eq 1 -and $m.classification -ceq 'SIMULATION_ONLY' -and
            $m.version -is [string] -and $m.version -cmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$' -and
            $m.revision -is [string] -and $m.revision -cmatch '^[0-9a-f]{7,40}$') {
            $payloadVersion = $m.version
            $payloadRevision = $m.revision
            $payloadManifestSha256 = $manifestDigest
            Add-Result 'N2_CLEAN_MACHINE_INSTALL' 'PENDING' "Manifest verified: $($m.files.Count) files, SHA-256 OK, installer-bound, classification=SIMULATION_ONLY, version=$($m.version)" 'Owner must still perform the actual clean-machine install per operator-guide.md §1 and attest N2.'
        }
        else {
            Add-Result 'N2_CLEAN_MACHINE_INSTALL' 'BLOCKED' 'Manifest verification failed' 'Payload is incomplete or tampered, or the manifest is not bound to the installer; do not install.'
        }
    }

    # ---- N3: Desktop GUI launch + walkthrough ----------------------------
    # Owner-attested gate: owner must launch desktop-ui.exe and walk through
    # all approved views. Script checks the binary exists only; never invokes
    # --help (that spawns a GUI window, not a headless check).
    $desktopExe = Join-Path $PackageRoot 'desktop-ui.exe'
    Assert-PlainPath $desktopExe
    if (-not (Test-Path -LiteralPath $desktopExe -PathType Leaf)) {
        Add-Result 'N3_DESKTOP_GUI_WALKTHROUGH' 'PENDING' "desktop-ui.exe not found at $desktopExe" 'Owner must launch desktop-ui.exe and walk through all approved views, then attest N3.'
    }
    else {
        Add-Result 'N3_DESKTOP_GUI_WALKTHROUGH' 'PENDING' "desktop-ui.exe present at $desktopExe" 'Owner must still complete the visual walkthrough of all approved views and attest N3.'
    }

    # ---- N4: Replay fixture determinism ----------------------------------
    # Owner must run the replay fixture twice and compare SHA-256. This script
    # prepares two isolated runs and records the command for the owner to
    # execute; PASSED only when owner-attested hashes match.
    $replayFixture = Join-Path $PackageRoot 'replay-fixture.json'
    Assert-PlainPath $replayFixture
    Add-Result 'N4_REPLAY_FIXTURE_DETERMINISM' 'PENDING' 'Owner: run replay fixture twice on isolated copies, compare SHA-256.' 'Record both hashes in the report.'

    # ---- N5: Win+L lock/unlock -------------------------------------------
    Add-Result 'N5_WIN_L_LOCK_UNLOCK' 'PENDING' 'Owner: press Win+L, unlock, sign in, explicit Resume; verify no account panels on first open.' 'Attest in report.'

    # ---- N6: Upgrade with backup + rollback -------------------------------
    Add-Result 'N6_UPGRADE_ROLLBACK' 'PENDING' 'Owner: -StageOnly upgrade with verified backup; rollback restores previous version.' 'Attest in report.'

    # ---- N7: No live trading / broker route --------------------------------
    # The candidate CLI is only exercised after payload integrity (N2 binding)
    # has been verified, so an unverified payload is never executed.
    $cliExe = Join-Path $PackageRoot 'hft-app.exe'
    Assert-PlainPath $cliExe
    if (-not (Test-Path -LiteralPath $cliExe -PathType Leaf)) {
        Add-Result 'N7_NO_LIVE_TRADING_ROUTE' 'BLOCKED' "hft-app.exe not found at $cliExe"
    }
    elseif ($null -eq $payloadManifestSha256) {
        Add-Result 'N7_NO_LIVE_TRADING_ROUTE' 'BLOCKED' 'Payload integrity must be verified before exercising the CLI for the live-trading route check.'
    }
    else {
        $liveTradingEnabled = $null
        $configOut = $null
        try {
            $configOut = & $cliExe validate-config --json 2>&1
            if ($LASTEXITCODE -eq 0) {
                $cfg = $configOut | ConvertFrom-Json
                $liveTradingEnabled = $cfg.live_trading_enabled
            }
        } catch { $liveTradingEnabled = $null }
        if ($liveTradingEnabled -eq $false) {
            Add-Result 'N7_NO_LIVE_TRADING_ROUTE' 'PASSED' "hft-app.exe validate-config --json reports live_trading_enabled=false; payload manifest SHA-256 verified." 'Owner must confirm no broker/order-route binary is bundled.'
        }
        elseif ($liveTradingEnabled -eq $true) {
            Add-Result 'N7_NO_LIVE_TRADING_ROUTE' 'BLOCKED' 'hft-app.exe validate-config --json reports live_trading_enabled=true' 'Candidate must not enable live trading; reject and rebuild.'
        }
        else {
            Add-Result 'N7_NO_LIVE_TRADING_ROUTE' 'PENDING' "hft-app.exe present ($((Get-Item -LiteralPath $cliExe).Length) bytes); validate-config --json did not return parseable live_trading_enabled." 'Owner must verify live_trading_enabled=false and confirm no broker/order-route binary is bundled.'
        }
    }

    # ---- Write report ----------------------------------------------------
    # Resolve relative ReportPath against $PWD (script location), not process CWD.
    $resolvedReportPath = if ([System.IO.Path]::IsPathRooted($ReportPath)) {
        [System.IO.Path]::GetFullPath($ReportPath)
    } else {
        [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $ReportPath))
    }
    Assert-PlainPath $resolvedReportPath
    $reportDir = Split-Path -Parent $resolvedReportPath
    if (-not (Test-Path -LiteralPath $reportDir -PathType Container)) {
        New-Item -ItemType Directory -Path $reportDir -Force | Out-Null
    }
    $releaseVersion = if ($payloadVersion) { $payloadVersion } else { '0.1.0-rc1' }
    $report = [pscustomobject]@{
        mission = 'V6-33'
        release_version = $releaseVersion
        revision = $payloadRevision
        payload_manifest_sha256 = $payloadManifestSha256
        installer_sha256 = $installerSha256
        package_root = (Resolve-Path -LiteralPath $PackageRoot).Path
        work_root = $WorkRoot
        classification = 'SIMULATION_ONLY'
        blocked = $script:Blocked
        results = $script:Results.ToArray()
    }
    # CreateNew: acceptance evidence must never silently overwrite a prior report.
    $utf8 = [Text.UTF8Encoding]::new($false)
    $reportFile = [IO.File]::Open($resolvedReportPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    try {
        $reportBytes = $utf8.GetBytes(($report | ConvertTo-Json -Depth 5))
        $reportFile.Write($reportBytes, 0, $reportBytes.Length)
    } finally {
        $reportFile.Dispose()
    }

    Write-Host ""
    Write-Host "=== Summary ===" -ForegroundColor Cyan
    $script:Results | Format-Table -AutoSize | Out-String | Write-Host
    if ($script:Blocked) {
        Write-Host "RESULT: BLOCKED - resolve all BLOCKED gates before issuing VERIFIED." -ForegroundColor Red
        exit 1
    }
    $pending = @($script:Results | Where-Object { $_.status -eq 'PENDING' })
    if ($pending.Count -gt 0) {
        Write-Host "RESULT: PARTIAL - $($pending.Count) owner-attested gate(s) still PENDING; issue VERIFIED only after all PASSED." -ForegroundColor Yellow
        exit 2
    }
    Write-Host "RESULT: ALL GATES PASSED (owner-attested)." -ForegroundColor Green
    exit 0
}
catch {
    Write-Error "V6-33 acceptance failed: $($_.Exception.Message)" -ErrorAction Continue
    exit 3
}
