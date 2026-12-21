[CmdletBinding()]
param(
    [string]$ProjectRoot = (Split-Path -Parent $PSScriptRoot),
    [string]$Output = '',
    [switch]$KeepFixture
)

$ErrorActionPreference = 'Stop'
$ProjectRoot = [IO.Path]::GetFullPath($ProjectRoot)
$wrapperPath = Join-Path $ProjectRoot 'scripts\Invoke-TideLabBuild.ps1'
if (-not (Test-Path -LiteralPath $wrapperPath -PathType Leaf)) {
    throw "Wrapper not found: $wrapperPath"
}

$wrapperText = [IO.File]::ReadAllText($wrapperPath)
$defStart = $wrapperText.IndexOf('function Get-SourceRevision')
$defEnd = $wrapperText.IndexOf('# --- exclusive heavyweight lock', $defStart)
if ($defStart -lt 0 -or $defEnd -le $defStart) {
    throw 'Could not extract Write-Evidence definitions from the production wrapper.'
}
$definitions = $wrapperText.Substring($defStart, $defEnd - $defStart)

$fixtureRoot = Join-Path ([IO.Path]::GetTempPath()) ("tide-evidence-test-" + [Guid]::NewGuid().ToString('N'))
$reportDir = Join-Path $fixtureRoot 'reports'
New-Item -ItemType Directory -Force -Path $reportDir | Out-Null
$definitionsPath = Join-Path $fixtureRoot 'WriteEvidence.ps1'
[IO.File]::WriteAllText($definitionsPath, $definitions, [Text.UTF8Encoding]::new($false))

$Root = $ProjectRoot
$ReportDir = $reportDir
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

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Invoke-WriteCase([hashtable]$Data, [string]$Name) {
    $output = @(Write-Evidence $Data $Name)
    $pathLine = $output | Where-Object { "$_" -match '^evidence=' } | Select-Object -Last 1
    $returned = $output | Where-Object { "$_" -match '\.json$' } | Select-Object -Last 1
    $path = if ($returned) { "$returned" } elseif ($pathLine) { ("$pathLine" -replace '^evidence=', '' -replace ' status=.*$', '') } else { '' }
    return [pscustomobject]@{ Path = $path.Trim(); Output = $output }
}

try {
    $canonicalName = 'target-evidence.json'
    $canonicalPath = Join-Path $reportDir $canonicalName
    $artifactPath = Join-Path $fixtureRoot 'artifact.bin'
    [IO.File]::WriteAllBytes($artifactPath, [Text.Encoding]::UTF8.GetBytes('fixture artifact'))

    $gitExe = 'C:\Program Files\Git\cmd\git.exe'
    if (-not (Test-Path -LiteralPath $gitExe)) { $gitExe = (Get-Command git.exe -ErrorAction SilentlyContinue).Source }
    $expectedRevision = if ($gitExe) { (& $gitExe -C $ProjectRoot rev-parse --short HEAD).Trim() } else { 'unavailable' }
    $lockPath = Join-Path $ProjectRoot 'desktop\Cargo.lock'
    $expectedLockHash = Get-Sha256 $lockPath
    $expectedArtifactHash = Get-Sha256 $artifactPath

    # 1. Accepted receipt, provenance and artifact fingerprint.
    $accepted = Invoke-WriteCase @{
        status = 'BUILD_PASSED'
        exit_code = 0
        created_at = (Get-Date -Format o)
        cargo_started = $true
        artifacts = @($artifactPath)
        marker = 'accepted-v1'
    } $canonicalName
    $acceptedData = Get-Content -LiteralPath $canonicalPath -Raw | ConvertFrom-Json
    $canonicalHash = Get-Sha256 $canonicalPath
    $passed = $accepted.Path -eq $canonicalPath -and
        $acceptedData.revision -eq $expectedRevision -and
        $acceptedData.cargo_lock_sha256 -eq $expectedLockHash -and
        $acceptedData.artifact_sha256."$artifactPath" -eq $expectedArtifactHash
    Add-Result 'Accepted receipt binds revision, lock and artifact hashes' $passed `
        "revision=$($acceptedData.revision) lock=$($acceptedData.cargo_lock_sha256) artifact=$($acceptedData.artifact_sha256."$artifactPath")"

    # 2. Denied admission cannot replace accepted evidence.
    $denied = Invoke-WriteCase @{
        status = 'BLOCKED_COMMIT'
        exit_code = 4
        created_at = (Get-Date -Format o)
        cargo_started = $false
    } $canonicalName
    Add-Result 'Denied admission uses a unique attempt path and preserves accepted receipt' `
        ([bool]($denied.Path -ne $canonicalPath -and (Test-Path -LiteralPath $denied.Path) -and (Get-Sha256 $canonicalPath) -eq $canonicalHash)) `
        "attempt=$($denied.Path)"

    # 3. Failed execution cannot replace accepted evidence.
    $failed = Invoke-WriteCase @{
        status = 'BUILD_FAILED'
        exit_code = 1
        created_at = (Get-Date -Format o)
        cargo_started = $true
    } $canonicalName
    Add-Result 'Failed execution uses a unique attempt path and preserves accepted receipt' `
        ([bool]($failed.Path -ne $canonicalPath -and (Test-Path -LiteralPath $failed.Path) -and (Get-Sha256 $canonicalPath) -eq $canonicalHash)) `
        "attempt=$($failed.Path)"

    # 4. Probe and simulated outcomes are never canonical production evidence.
    $probe = Invoke-WriteCase @{
        status = 'BUILD_PASSED'
        mode = 'probe'
        probe_only = $true
        exit_code = 0
        cargo_started = $false
    } $canonicalName
    $simulated = Invoke-WriteCase @{
        status = 'SIMULATED_ADMISSION_PASS_NO_LAUNCH'
        simulated = $true
        exit_code = 8
        cargo_started = $false
    } $canonicalName
    Add-Result 'Probe and simulated outcomes cannot claim the canonical production receipt' `
        ([bool]($probe.Path -ne $canonicalPath -and $simulated.Path -ne $canonicalPath -and $probe.Path -ne $simulated.Path -and (Get-Sha256 $canonicalPath) -eq $canonicalHash)) `
        "probe=$($probe.Path) simulated=$($simulated.Path)"

    # 5. Repeated denied attempts receive distinct paths.
    $paths = @()
    foreach ($i in 1..5) {
        $attempt = Invoke-WriteCase @{
            status = 'BLOCKED_RAM'
            exit_code = 4
            created_at = (Get-Date -Format o)
            cargo_started = $false
            attempt_index = $i
        } $canonicalName
        $paths += $attempt.Path
    }
    $uniquePaths = @($paths | Sort-Object -Unique)
    Add-Result 'Repeated denied attempts receive unique paths' `
        ([bool]($paths.Count -eq 5 -and $uniquePaths.Count -eq 5 -and ($paths | Where-Object { -not (Test-Path -LiteralPath $_) }).Count -eq 0 -and (Get-Sha256 $canonicalPath) -eq $canonicalHash)) `
        "paths=$($paths -join ';')"

    # 6. Interrupted accepted write leaves accepted evidence intact.
    $childScript = Join-Path $fixtureRoot 'child-write.ps1'
    @'
param([string]$DefinitionsPath, [string]$FixtureReportDir, [string]$FixtureRoot, [int]$PayloadChars)
$Root = $FixtureRoot
$ReportDir = $FixtureReportDir
. $DefinitionsPath
$Data = @{
    status = 'BUILD_PASSED'
    exit_code = 0
    created_at = (Get-Date -Format o)
    cargo_started = $true
    marker = 'interrupted-should-not-replace'
    payload = 'x' * $PayloadChars
}
Write-Evidence $Data 'target-evidence.json'
'@ | Set-Content -LiteralPath $childScript -Encoding UTF8
    $powershell = (Get-Command powershell.exe -ErrorAction Stop).Source
    $childOut = Join-Path $fixtureRoot 'child-out.txt'
    $childErr = Join-Path $fixtureRoot 'child-err.txt'
    $child = Start-Process -FilePath $powershell -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $childScript, '-DefinitionsPath', $definitionsPath, '-FixtureReportDir', $reportDir, '-FixtureRoot', $ProjectRoot, '-PayloadChars', '33554432') -PassThru -WindowStyle Hidden -RedirectStandardOutput $childOut -RedirectStandardError $childErr
    $sawTemp = $false
    $deadline = (Get-Date).AddSeconds(20)
    while (-not $child.HasExited -and (Get-Date) -lt $deadline) {
        if (@(Get-ChildItem -LiteralPath $reportDir -File -Filter '*.tmp-*' -ErrorAction SilentlyContinue).Count -gt 0) {
            $sawTemp = $true
            Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue
            break
        }
        Start-Sleep -Milliseconds 2
    }
    if (-not $child.HasExited) { Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue }
    $child.WaitForExit()
    Add-Result 'Interrupted accepted write is atomic and preserves the prior accepted receipt' `
        ([bool]($sawTemp -and (Get-Sha256 $canonicalPath) -eq $canonicalHash)) `
        "sawTemp=$sawTemp childExited=$($child.HasExited)"

    # 7. Concurrent denied attempts cannot overwrite one another.
    $concurrentChild = Join-Path $fixtureRoot 'child-concurrent.ps1'
    @'
param([string]$DefinitionsPath, [string]$FixtureReportDir, [string]$FixtureRoot, [string]$BarrierFile)
$Root = $FixtureRoot
$ReportDir = $FixtureReportDir
. $DefinitionsPath
while (-not (Test-Path -LiteralPath $BarrierFile)) { Start-Sleep -Milliseconds 5 }
Start-Sleep -Milliseconds (($PID % 17) * 2)
$Data = @{
    status = 'BLOCKED_COMMIT'
    exit_code = 4
    created_at = (Get-Date -Format o)
    cargo_started = $false
    child_pid = $PID
}
Write-Evidence $Data 'target-evidence.json'
'@ | Set-Content -LiteralPath $concurrentChild -Encoding UTF8
    $barrier = Join-Path $fixtureRoot 'go.signal'
    $processes = @()
    $outFiles = @()
    foreach ($i in 1..4) {
        $outFile = Join-Path $fixtureRoot "concurrent-out-$i.txt"
        $errFile = Join-Path $fixtureRoot "concurrent-err-$i.txt"
        $proc = Start-Process -FilePath $powershell -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $concurrentChild, '-DefinitionsPath', $definitionsPath, '-FixtureReportDir', $reportDir, '-FixtureRoot', $ProjectRoot, '-BarrierFile', $barrier) -PassThru -WindowStyle Hidden -RedirectStandardOutput $outFile -RedirectStandardError $errFile
        $processes += $proc
        $outFiles += $outFile
    }
    Start-Sleep -Milliseconds 800
    [IO.File]::WriteAllText($barrier, 'go')
    $deadline = (Get-Date).AddSeconds(20)
    foreach ($proc in $processes) {
        while (-not $proc.HasExited -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 50 }
        if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
        $proc.WaitForExit()
    }
    $concurrentPaths = @()
    foreach ($outFile in $outFiles) {
        if (Test-Path -LiteralPath $outFile) {
            $line = Get-Content -LiteralPath $outFile | Where-Object { $_ -match '^evidence=' } | Select-Object -Last 1
            if ($line) { $concurrentPaths += ($line -replace '^evidence=', '' -replace ' status=.*$', '') }
        }
    }
    Add-Result 'Concurrent denied attempts produce distinct files and preserve accepted receipt' `
        ([bool]($concurrentPaths.Count -eq 4 -and @($concurrentPaths | Sort-Object -Unique).Count -eq 4 -and ($concurrentPaths | Where-Object { -not (Test-Path -LiteralPath $_) }).Count -eq 0 -and (Get-Sha256 $canonicalPath) -eq $canonicalHash)) `
        "paths=$($concurrentPaths -join ';')"
}
catch {
    Add-Result 'Harness completed without an unexpected error' $false $_.Exception.Message
}
finally {
    $failedCount = @($results | Where-Object { -not $_.passed }).Count
    $summary = [ordered]@{
        passed = ($results.Count - $failedCount)
        failed = $failedCount
        total = $results.Count
        fixture_kept = [bool]$KeepFixture
        fixture_root = if ($KeepFixture) { $fixtureRoot } else { $null }
        results = $results
    }
    $summaryJson = $summary | ConvertTo-Json -Depth 6
    Write-Output $summaryJson
    if ($Output) {
        $outputPath = [IO.Path]::GetFullPath($Output)
        $parent = Split-Path -Parent $outputPath
        if ($parent -and -not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
        $tempOutput = "$outputPath.tmp-$PID-$([Guid]::NewGuid().ToString('N'))"
        [IO.File]::WriteAllText($tempOutput, $summaryJson + "`n", [Text.UTF8Encoding]::new($false))
        Move-Item -LiteralPath $tempOutput -Destination $outputPath -Force
    }
    if (-not $KeepFixture) {
        $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
        $resolvedFixture = [IO.Path]::GetFullPath($fixtureRoot)
        if ($resolvedFixture.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -and (Split-Path -Leaf $resolvedFixture) -like 'tide-evidence-test-*') {
            Remove-Item -LiteralPath $resolvedFixture -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if (@($results | Where-Object { -not $_.passed }).Count -gt 0) { exit 1 }
exit 0
