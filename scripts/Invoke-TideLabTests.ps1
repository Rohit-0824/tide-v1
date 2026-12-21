[CmdletBinding()]
param(
    [switch]$List,
    [string]$Test,
    [switch]$Remaining,
    [string]$ArtifactReceipt,
    [string[]]$ArgsProbe
)
# M02 minimal executable-test runner. Never invokes Cargo.
# Validates the M01 artifact receipt, then executes the preserved test binary directly.
# -ArtifactReceipt / -ArgsProbe are test-only probes; their evidence is marked simulated.
$ErrorActionPreference = 'Continue'
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$M02 = Join-Path $Root 'reports\m02'
New-Item -ItemType Directory -Path $M02 -Force | Out-Null
$ReceiptPath = if ($ArtifactReceipt) { $ArtifactReceipt } else { Join-Path $Root 'reports\t00b\replay-artifact.json' }
$Simulated = $PSBoundParameters.ContainsKey('ArtifactReceipt') -or $PSBoundParameters.ContainsKey('ArgsProbe')
$ResultsPath = if ($Simulated) { Join-Path $M02 'negative-raw.json' } else { Join-Path $M02 'replay-results.json' }
$TargetRoot = [IO.Path]::GetFullPath((Join-Path $Root 'lab\target')) + [IO.Path]::DirectorySeparatorChar

function Emit([string]$status, [string]$reason, [hashtable]$extra = @{}) {
    $ev = [ordered]@{ status = $status; reason = $reason; simulated = $Simulated; recorded_at = (Get-Date -Format o) }
    foreach ($k in $extra.Keys) { $ev[$k] = $extra[$k] }
    $ev | ConvertTo-Json -Depth 5
    switch ($status) {
        'PASS' { exit 0 } 'FAIL' { exit 1 } 'NOT_RUN' { exit 2 }
        'STALE' { exit 3 } 'ARTIFACT_UNVERIFIED' { exit 4 } 'BLOCKED' { exit 5 }
        default { exit 1 }
    }
}

$LockDir = Join-Path $Root '.tmp'
New-Item -ItemType Directory -Path $LockDir -Force | Out-Null
$LockPath = Join-Path $LockDir '.tide-heavy.lock'
try {
    $lockStream = [IO.File]::Open($LockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
} catch {
    Emit 'BLOCKED' 'HEAVY_OPERATION_LOCK_DENIED' @{ lock = $LockPath }
}

try {
if (-not (Test-Path -LiteralPath $ReceiptPath)) { Emit 'ARTIFACT_UNVERIFIED' 'RECEIPT_MISSING' @{ receipt = $ReceiptPath } }
$receipt = Get-Content -LiteralPath $ReceiptPath -Raw | ConvertFrom-Json
if ($receipt.status -ne 'ARTIFACT_VERIFIED') { Emit 'ARTIFACT_UNVERIFIED' 'RECEIPT_NOT_VERIFIED' @{ receipt_status = $receipt.status } }
if (-not ("$($receipt.package)" -like 'tide-lab*' -and "$($receipt.target)" -like 'replay*')) {
    Emit 'ARTIFACT_UNVERIFIED' 'TARGET_IDENTITY_INVALID' @{ package = "$($receipt.package)"; target = "$($receipt.target)" }
}
$Exe = $null
try { $Exe = [IO.Path]::GetFullPath([string]$receipt.executable) } catch {}
if (-not $Exe -or -not $Exe.StartsWith($TargetRoot, [StringComparison]::OrdinalIgnoreCase) -or [IO.Path]::GetExtension($Exe) -ne '.exe') {
    Emit 'ARTIFACT_UNVERIFIED' 'UNSAFE_EXE_PATH' @{ executable = "$($receipt.executable)"; allowed_root = $TargetRoot }
}
if (-not (Test-Path -LiteralPath $Exe)) { Emit 'ARTIFACT_UNVERIFIED' 'EXE_MISSING' @{ executable = $Exe } }
$Hash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash.ToLowerInvariant()
if ($Hash -ne "$($receipt.sha256)") { Emit 'ARTIFACT_UNVERIFIED' 'EXE_HASH_MISMATCH' @{ current_sha256 = $Hash; receipt_sha256 = "$($receipt.sha256)" } }
$stale = @()
foreach ($p in $receipt.fingerprints.PSObject.Properties) {
    $fp = Join-Path $Root $p.Name
    if (-not (Test-Path -LiteralPath $fp) -or (Get-FileHash -LiteralPath $fp -Algorithm SHA256).Hash.ToLowerInvariant() -ne $p.Value) { $stale += $p.Name }
}
if ($stale.Count -gt 0) { Emit 'STALE' ('SOURCE_FINGERPRINT_CHANGED ' + ($stale -join ',')) @{ invalidating_inputs = $stale } }

# --- runtime admission (direct execution profile, not a compile profile) ---
# Justified for running an already-built 9 MB test binary (measured 12-26 ms per test):
# no rustc/linker is involved, so the compile reserves do not apply.
$os = Get-CimInstance Win32_OperatingSystem
$freeRam = [math]::Round($os.FreePhysicalMemory / 1MB, 3)
$freeCommit = [math]::Round($os.FreeVirtualMemory / 1MB, 3)
$tempDrive = ([IO.Path]::GetPathRoot($env:TEMP)).Substring(0, 1)
$freeDisk = [math]::Round((Get-PSDrive -Name $tempDrive).Free / 1GB, 3)
$minRam = 0.2; $minCommit = 0.3; $minDisk = 0.5
$resources = [ordered]@{ free_ram_gb = $freeRam; free_commit_gb = $freeCommit; free_disk_gb = $freeDisk; temp_drive = $tempDrive
    admission = [ordered]@{ min_ram_gb = $minRam; min_commit_gb = $minCommit; min_disk_gb = $minDisk; profile = 'direct-execution' } }
if ($freeRam -lt $minRam -or $freeCommit -lt $minCommit -or $freeDisk -lt $minDisk) {
    Emit 'BLOCKED' 'RESOURCE_ADMISSION' @{ resources = $resources }
}

$listLines = & $Exe --list 2>&1
if ($LASTEXITCODE -ne 0) { Emit 'FAIL' 'LIST_FAILED' @{ exit_code = $LASTEXITCODE } }
$Tests = @($listLines | ForEach-Object { if ("$_" -match '^(\S+): test$') { $Matches[1] } })
if ($Tests.Count -eq 0) { Emit 'FAIL' 'EMPTY_INVENTORY' }
if ($List) { $Tests; Write-Output ("{0} tests listed" -f $Tests.Count); exit 0 }

function Invoke-One([string]$name) {
    $cliArgs = @('--exact', $name, '--test-threads=1') + @($ArgsProbe)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $out = (& $Exe @cliArgs 2>&1 | Out-String).Trim()
    $code = $LASTEXITCODE
    $sw.Stop()
    $ran = 0; $passed = 0; $failed = 0; $ignored = 0
    if ($out -match 'running (\d+) tests?') { $ran = [int]$Matches[1] }
    if ($out -match '(\d+) passed') { $passed = [int]$Matches[1] }
    if ($out -match '(\d+) failed') { $failed = [int]$Matches[1] }
    if ($out -match '(\d+) ignored') { $ignored = [int]$Matches[1] }
    # A PASS receipt requires a real matched test and a real pass: exit 0 alone is not enough.
    $status = if ($code -eq 0 -and $ran -eq 1 -and $passed -eq 1 -and $failed -eq 0) { 'PASS' } else { 'FAIL' }
    $entry = [ordered]@{
        test = $name; status = $status; exit_code = $code; executed = $ran; passed = $passed; failed = $failed; ignored = $ignored
        duration_ms = $sw.ElapsedMilliseconds; artifact_sha256 = $Hash
        command = ('"{0}" {1}' -f $Exe, ($cliArgs -join ' ')); simulated = $Simulated
        recorded_at = (Get-Date -Format o); output = $out
    }
    $store = @()
    if (Test-Path -LiteralPath $ResultsPath) {
        $prev = Get-Content -LiteralPath $ResultsPath -Raw | ConvertFrom-Json
        $store = @($prev.results | Where-Object { $_.test -ne $name })
    }
    $all = @($store) + @([pscustomobject]$entry)
    [ordered]@{ artifact_sha256 = $Hash; results = $all } | ConvertTo-Json -Depth 6 |
        Set-Content -LiteralPath $ResultsPath -Encoding UTF8
    Write-Host ("{0}: exec={1} pass={2} fail={3} exit={4} ms={5} => {6}" -f $name, $ran, $passed, $failed, $code, $sw.ElapsedMilliseconds, $status)
    return $status
}

if ($Test) {
    if ($Tests -notcontains $Test) { Emit 'NOT_RUN' 'TEST_NOT_IN_INVENTORY' @{ requested = $Test; inventory = $Tests } }
    $status = Invoke-One $Test
    if ($status -eq 'PASS') { Emit 'PASS' 'TEST_PASSED' @{ test = $Test; artifact_sha256 = $Hash; resources = $resources } }
    Emit 'FAIL' 'TEST_FAILED' @{ test = $Test; artifact_sha256 = $Hash; resources = $resources }
}

if ($Remaining) {
    $done = @()
    if (Test-Path -LiteralPath $ResultsPath) {
        $done = @((Get-Content -LiteralPath $ResultsPath -Raw | ConvertFrom-Json).results |
            Where-Object { $_.status -eq 'PASS' -and $_.artifact_sha256 -eq $Hash -and -not $_.simulated } | ForEach-Object { $_.test })
    }
    $m01 = Join-Path $Root 'reports\t00b\costs-result.json'
    if (Test-Path -LiteralPath $m01) {
        $costReceipt = Get-Content -LiteralPath $m01 -Raw | ConvertFrom-Json
        if ($costReceipt.status -eq 'PASS' -and $costReceipt.artifact_sha256 -eq $Hash -and -not $costReceipt.simulated) { $done += 'costs' }
    }
    $todo = @($Tests | Where-Object { $done -notcontains $_ })
    if ($todo.Count -eq 0) { Write-Output '0 remaining tests'; Emit 'PASS' 'NO_REMAINING_TESTS' @{ inventory = $Tests } }
    $allPass = $true
    foreach ($t in $todo) { if ((Invoke-One $t) -ne 'PASS') { $allPass = $false } }
    if ($allPass) { Emit 'PASS' 'ALL_REMAINING_PASSED' @{ executed_tests = $todo; artifact_sha256 = $Hash; resources = $resources } }
    Emit 'FAIL' 'REMAINING_TESTS_FAILED' @{ executed_tests = $todo }
}
Emit 'NOT_RUN' 'NO_SELECTION' @{ hint = 'use -List, -Test <name> or -Remaining' }

} finally {
    $lockStream.Dispose()
}
