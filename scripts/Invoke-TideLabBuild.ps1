[CmdletBinding()]
param(
    [double]$MinFreePhysicalGB = 0.0,
    [double]$MinFreeVirtualGB = 3.0,
    [double]$MinDiskFreeGB = 2.0,
    [int]$TimeoutSeconds = 600,
    [double]$SimulateFreePhysicalGB = -1,
    [double]$SimulateFreeVirtualGB = -1,
    [double]$SimulateDiskFreeGB = -1,
    [switch]$FailureProbe,
    [switch]$MissingArtifactProbe,
    [switch]$UniqueReceipt,
    [ValidateSet('replay', 'lib-tests', 'app', 'agents-app', 'core-types', 'risk-engine', 'market-data', 'simulator', 'event-journal', 'oms', 'crash-helper', 'hft-app', 'hft-app-bin', 'hft-app-app', 'hft-app-release', 'desktop-ui-lib', 'desktop-ui-bin', 'desktop-ui-app', 'desktop-ui-release')]
    [string]$Target = 'replay'
)
# T00B minimal resource-gated lab build wrapper.
# Adaptive admission policy (owner-authorized 2027-01-01): physical RAM is no
# longer a hard gate; virtual commit (>=3.0 GB) and project/temp disk (>=2.0 GB)
# remain mandatory, and Cargo always runs -j 1 to cap peak RSS on the 8 GB host.
# Denial still never launches Cargo. Set -MinFreePhysicalGB to re-enable a floor.
$ErrorActionPreference = 'Continue'
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$Lab = Join-Path $Root 'lab'
$desktopTargets = @('core-types', 'risk-engine', 'market-data', 'simulator', 'event-journal', 'oms', 'crash-helper', 'hft-app', 'hft-app-bin', 'hft-app-app', 'hft-app-release', 'desktop-ui-lib', 'desktop-ui-bin', 'desktop-ui-app', 'desktop-ui-release')
$WorkDir = if ($Target -in $desktopTargets) { Join-Path $Root 'desktop' } else { $Lab }
$ReportDir = if ($Target -eq 'replay') { Join-Path $Root 'reports\t00b' } elseif ($Target -eq 'core-types') { Join-Path $Root 'reports\m04a' } elseif ($Target -eq 'risk-engine') { Join-Path $Root 'reports\m04b' } elseif ($Target -eq 'market-data') { Join-Path $Root 'reports\m04c\recovery' } elseif ($Target -eq 'simulator') { Join-Path $Root 'reports\m04d' } elseif ($Target -eq 'event-journal') { Join-Path $Root 'reports\m04e' } elseif ($Target -in @('oms', 'crash-helper')) { Join-Path $Root 'reports\m04f1' } elseif ($Target -eq 'hft-app') { Join-Path $Root 'reports\m04' } else { Join-Path $Root 'reports\m03' }
$CargoJsonName = if ($Target -eq 'replay') { 'cargo-build.jsonl' } elseif ($Target -eq 'core-types') { 'core-types-cargo.jsonl' } else { "$Target-cargo.jsonl" }
if ($UniqueReceipt) {
    $ReportDir = Join-Path $Root 'reports\master\evidence'
    $CargoJsonName = "$Target-cargo-$([Guid]::NewGuid().ToString('N')).jsonl"
}
New-Item -ItemType Directory -Path $ReportDir -Force | Out-Null
$LockDir = Join-Path $Root '.tmp'
New-Item -ItemType Directory -Path $LockDir -Force | Out-Null
$LockPath = Join-Path $LockDir '.tide-heavy.lock'
$LabInputs = @(
    'lab\Cargo.toml', 'lab\Cargo.lock', 'lab\src\lib.rs', 'lab\src\agents.rs',
    'lab\src\main.rs', 'lab\src\bin\agents.rs', 'lab\src\agents\tests.rs',
    'lab\tests\replay.rs', 'lab\fixtures\rounds.csv', 'lab\fixtures\expected.txt'
)
if ($Target -eq 'core-types') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock', 'desktop\src\core-types\Cargo.toml')
    $ct = Join-Path $Root 'desktop\src\core-types'
    $LabInputs += @(Get-ChildItem -LiteralPath $ct -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
        'desktop\src\core-types\' + $_.FullName.Substring($ct.Length + 1)
    })
} elseif ($Target -eq 'risk-engine') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    foreach ($pkg in @('risk-engine', 'core-types')) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} elseif ($Target -eq 'market-data') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    foreach ($pkg in @('market-data', 'core-types')) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} elseif ($Target -eq 'simulator') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    foreach ($pkg in @('simulator', 'core-types')) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} elseif ($Target -eq 'event-journal') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    foreach ($pkg in @('event-journal', 'core-types')) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} elseif ($Target -eq 'oms') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    foreach ($pkg in @('oms', 'event-journal', 'market-data', 'risk-engine', 'simulator', 'core-types')) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} elseif ($Target -eq 'crash-helper') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    foreach ($pkg in @('oms', 'event-journal', 'market-data', 'risk-engine', 'simulator', 'core-types')) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} elseif ($Target -like 'hft-app*' -or $Target -like 'desktop-ui*') {
    $LabInputs = @('desktop\Cargo.toml', 'desktop\Cargo.lock')
    $packages = @('hft-app', 'oms', 'event-journal', 'market-data', 'risk-engine', 'simulator', 'core-types', 'session-lock')
    if ($Target -like 'desktop-ui*') {
        $packages += 'desktop-ui'
        $LabInputs += @('lab\Cargo.toml', 'lab\fixtures\rounds.csv')
        if (Test-Path -LiteralPath (Join-Path $Lab 'build.rs')) { $LabInputs += 'lab\build.rs' }
        $LabInputs += @(Get-ChildItem -LiteralPath (Join-Path $Lab 'src') -Recurse -File | ForEach-Object {
            'lab\' + $_.FullName.Substring($Lab.Length + 1)
        })
    }
    foreach ($pkg in $packages) {
        $pd = Join-Path $Root "desktop\src\$pkg"
        $LabInputs += @(Get-ChildItem -LiteralPath $pd -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            "desktop\src\$pkg\" + $_.FullName.Substring($pd.Length + 1)
        })
    }
} else {
foreach ($sub in @('src', 'tests', 'fixtures')) {
    $dir = Join-Path $Lab $sub
    if (Test-Path -LiteralPath $dir) {
        $LabInputs += @(Get-ChildItem -LiteralPath $dir -Recurse -File | ForEach-Object {
            'lab\' + $_.FullName.Substring($Lab.Length + 1)
        })
    }
}
if (Test-Path -LiteralPath (Join-Path $Lab 'build.rs')) { $LabInputs += 'lab\build.rs' }
}
$LabInputs = @($LabInputs | Sort-Object -Unique)

function Get-Resources {
    $os = Get-CimInstance Win32_OperatingSystem
    $tempDrive = ([IO.Path]::GetPathRoot($env:TEMP)).Substring(0, 1)
    $simulated = @()
    $freeRam = [math]::Round($os.FreePhysicalMemory / 1MB, 3)
    $freeVirt = [math]::Round($os.FreeVirtualMemory / 1MB, 3)
    if ($SimulateFreePhysicalGB -ge 0) { $freeRam = $SimulateFreePhysicalGB; $simulated += 'FreePhysicalGB' }
    if ($SimulateFreeVirtualGB -ge 0) { $freeVirt = $SimulateFreeVirtualGB; $simulated += 'FreeVirtualGB' }
    $disk = @{}
    foreach ($d in @('C', 'E', $tempDrive)) {
        $drv = Get-PSDrive -Name $d -ErrorAction SilentlyContinue
        $v = if ($drv) { [math]::Round($drv.Free / 1GB, 3) } else { -1 }
        if ($SimulateDiskFreeGB -ge 0) { $v = $SimulateDiskFreeGB; if ($simulated -notcontains 'DiskFreeGB') { $simulated += 'DiskFreeGB' } }
        $disk[$d] = $v
    }
    $compilers = @(Get-Process cargo, rustc, gcc, ld, cc1plus, cc1 -ErrorAction SilentlyContinue |
        ForEach-Object { "$($_.ProcessName):$($_.Id)" })
    return [PSCustomObject]@{
        FreePhysicalGB = $freeRam; FreeVirtualGB = $freeVirt
        TotalPhysicalGB = [math]::Round($os.TotalVisibleMemorySize / 1MB, 3)
        TotalVirtualGB = [math]::Round($os.TotalVirtualMemorySize / 1MB, 3)
        DiskFreeGB = $disk; TempDrive = $tempDrive
        ActiveCompilerProcesses = $compilers; SimulatedFields = $simulated
    }
}

function Get-Fingerprints {
    $map = [ordered]@{}
    foreach ($rel in $LabInputs) {
        $p = Join-Path $Root $rel
        $map[$rel] = if (Test-Path -LiteralPath $p) { (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLowerInvariant() } else { 'MISSING' }
    }
    return $map
}

function Get-TargetSizeMB {
    $t = Join-Path $WorkDir 'target'
    if (-not (Test-Path -LiteralPath $t)) { return 0 }
    $sum = (Get-ChildItem -LiteralPath $t -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) { return 0 }
    return [math]::Round($sum / 1MB, 3)
}

function Invoke-Captured {
    param([string]$FilePath, [string[]]$ArgList, [string]$WorkDir)
    $out = Join-Path $env:TEMP ("tidebuild-out-" + [guid]::NewGuid().ToString('N') + ".txt")
    $errF = Join-Path $env:TEMP ("tidebuild-err-" + [guid]::NewGuid().ToString('N') + ".txt")
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $FilePath -ArgumentList $ArgList -WorkingDirectory $WorkDir `
        -RedirectStandardOutput $out -RedirectStandardError $errF -NoNewWindow -PassThru
    $peakMB = 0.0; $timedOut = $false; $killVerified = $false
    while (-not $proc.HasExited) {
        $ws = (Get-Process cargo, rustc, gcc, ld, cc1plus, cc1 -ErrorAction SilentlyContinue |
            Measure-Object -Property WorkingSet64 -Sum).Sum
        if ($ws -and ([double]$ws / 1MB) -gt $peakMB) { $peakMB = [math]::Round([double]$ws / 1MB, 1) }
        if ($sw.Elapsed.TotalSeconds -gt $TimeoutSeconds) {
            $timedOut = $true
            & taskkill.exe /PID $proc.Id /T /F 2>$null | Out-Null
            if ($proc.WaitForExit(5000)) { $killVerified = $true }
            else {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                if ($proc.WaitForExit(5000)) { $killVerified = $true }
            }
            break
        }
        Start-Sleep -Seconds 1
        $proc.Refresh()
    }
    if (-not $proc.HasExited) { $proc.WaitForExit(5000) | Out-Null }
    if ($proc.HasExited) { $proc.WaitForExit() }   # populates ExitCode reliably after redirected output
    $proc.Refresh()
    if ($timedOut -and $proc.HasExited) { $killVerified = $true }
    $sw.Stop()
    $code = if ($timedOut) { 124 } else { $proc.ExitCode }
    $r = [PSCustomObject]@{
        ExitCode = $code; TimedOut = $timedOut; KillVerified = $killVerified
        DurationSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 3)
        SampledPeakProcessTreeMB = $peakMB
        Stdout = if (Test-Path -LiteralPath $out) { Get-Content -LiteralPath $out -Raw } else { '' }
        Stderr = if (Test-Path -LiteralPath $errF) { Get-Content -LiteralPath $errF -Raw } else { '' }
    }
    Remove-Item -LiteralPath $out, $errF -Force -ErrorAction SilentlyContinue
    return $r
}

function Get-SourceRevision {
    $gitExe = (Get-Command git.exe -ErrorAction SilentlyContinue).Source
    if (-not $gitExe) {
        foreach ($candidate in @('C:\Program Files\Git\cmd\git.exe', 'C:\Program Files\Git\bin\git.exe')) {
            if (Test-Path -LiteralPath $candidate) { $gitExe = $candidate; break }
        }
    }
    if (-not $gitExe) { return 'unavailable' }
    $rev = & $gitExe -C $Root rev-parse --short HEAD 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $rev) { return 'unavailable' }
    return "$rev".Trim()
}

function Write-Evidence([hashtable]$Data, [string]$Name) {
    # Bind the receipt to the source revision and dependency lock.
    if (-not $Data.ContainsKey('revision')) { $Data.revision = Get-SourceRevision }
    if (-not $Data.ContainsKey('cargo_lock_sha256')) {
        $lockPath = Join-Path $Root 'desktop\Cargo.lock'
        if (Test-Path -LiteralPath $lockPath) {
            $Data.cargo_lock_sha256 = (Get-FileHash -LiteralPath $lockPath -Algorithm SHA256).Hash.ToLowerInvariant()
        }
    }
    if ($Data.ContainsKey('artifacts') -and $Data.artifacts) {
        $hashes = @{}
        foreach ($artifact in @($Data.artifacts)) {
            if ($artifact -and (Test-Path -LiteralPath $artifact)) {
                $hashes["$artifact"] = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
            }
        }
        if ($hashes.Count -gt 0) { $Data.artifact_sha256 = $hashes }
    }
    # Only an accepted successful outcome may claim the canonical receipt name.
    # Denied, failed, interrupted or simulated attempts get a unique path so a
    # historical accepted receipt can never be overwritten. Probe and simulated
    # outcomes are never production acceptance, even if a probe reports success.
    $accepted = $Data.status -eq 'BUILD_PASSED' -and -not $Data.probe_only -and -not $Data.simulated -and $Data.mode -ne 'probe'
    $finalName = if ($accepted -and -not $UniqueReceipt) { $Name } else {
        $stamp = Get-Date -Format 'yyyyMMddTHHmmssfff'
        $unique = [Guid]::NewGuid().ToString('N')
        [IO.Path]::GetFileNameWithoutExtension($Name) + "-attempt-$stamp-$PID-$unique.json"
    }
    $path = Join-Path $ReportDir $finalName
    $temp = "$path.tmp-$PID-$([Guid]::NewGuid().ToString('N'))"
    ($Data | ConvertTo-Json -Depth 6) | Set-Content -LiteralPath $temp -Encoding UTF8
    Move-Item -LiteralPath $temp -Destination $path -Force
    Write-Output "evidence=$path status=$($Data.status) exit=$($Data.exit_code)"
    return $path
}

# --- exclusive heavyweight lock (held for the whole operation) ---
$lockStream = $null
try {
    $lockStream = [IO.File]::Open($LockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
} catch {
    $ev = @{ status = 'LOCK_DENIED'; exit_code = 3; mode = $(if ($FailureProbe) { 'failure-probe' } elseif ($MissingArtifactProbe) { 'missing-artifact-probe' } else { 'build' }); created_at = (Get-Date -Format o); cargo_started = $false }
    Write-Evidence $ev 'build-lock-denied.json'
    exit 3
}

try {
    $isProbe = $FailureProbe -or $MissingArtifactProbe
    $isSimulated = ($SimulateFreePhysicalGB -ge 0) -or ($SimulateFreeVirtualGB -ge 0) -or ($SimulateDiskFreeGB -ge 0)
    $evidenceName = if ($Target -ne 'replay') { if ($isProbe -or $isSimulated) { "$Target-probe-latest.json" } else { "$Target-evidence.json" } }
                    elseif ($isProbe -or $isSimulated) { 'build-probe-latest.json' } else { 'build-evidence.json' }
    $before = Get-Resources
    $fingerBefore = Get-Fingerprints
    $targetBeforeMB = Get-TargetSizeMB

    if ($FailureProbe -or $MissingArtifactProbe) {
        $r = if ($FailureProbe) { Invoke-Captured 'cmd.exe' @('/c', 'exit 7') $Lab }
             else { Invoke-Captured 'cmd.exe' @('/c', 'echo probe-ok') $Lab }
        $artifacts = @()
        if (-not $FailureProbe -and $r.Stdout) {
            foreach ($line in ($r.Stdout -split "`n")) {
                try { $j = $line | ConvertFrom-Json; if ($j.executable) { $artifacts += $j.executable } } catch {}
            }
        }
        $status = if ($FailureProbe) { 'BUILD_FAILED' } elseif ($artifacts.Count -eq 1) { 'BUILD_PASSED' } else { 'ARTIFACT_UNVERIFIED' }
        $exit = if ($FailureProbe) { 7 } elseif ($artifacts.Count -eq 1) { 0 } else { 5 }
        Write-Evidence @{ status = $status; mode = 'probe'; probe_only = $true; exit_code = $exit; cargo_started = $false;
            duration_seconds = $r.DurationSeconds; resources_before = $before; command = $(if ($FailureProbe) { 'cmd /c exit 7' } else { 'cmd /c echo probe-ok' }) } $evidenceName
        exit $exit
    }

    # --- validate supported target + GNU toolchain ---
    $targetOk = switch ($Target) {
        'replay' { (Select-String -LiteralPath (Join-Path $Lab 'tests\replay.rs') -Pattern 'fn costs' -Quiet) -and
                   (Select-String -LiteralPath (Join-Path $Lab 'src\lib.rs') -Pattern 'pub fn fees' -Quiet) }
        'lib-tests' { Test-Path -LiteralPath (Join-Path $Lab 'src\agents\tests.rs') }
        'app' { Test-Path -LiteralPath (Join-Path $Lab 'src\main.rs') }
        'agents-app' { Test-Path -LiteralPath (Join-Path $Lab 'src\bin\agents.rs') }
        'core-types' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\core-types\Cargo.toml') -Pattern 'name = "core-types"' -Quiet) -and
                       (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\core-types\src\lib.rs')) }
        'risk-engine' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\risk-engine\Cargo.toml') -Pattern 'name = "risk-engine"' -Quiet) -and
                        (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\risk-engine\src\lib.rs')) }
        'market-data' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\market-data\Cargo.toml') -Pattern 'name = "market-data"' -Quiet) -and
                        (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\market-data\src\lib.rs')) }
        'simulator' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\simulator\Cargo.toml') -Pattern 'name = "simulator"' -Quiet) -and
                       (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\simulator\src\lib.rs')) }
        'event-journal' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\event-journal\Cargo.toml') -Pattern 'name = "event-journal"' -Quiet) -and
                          (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\event-journal\src\lib.rs')) }
        'oms' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\oms\Cargo.toml') -Pattern 'name = "oms"' -Quiet) -and
                (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\oms\src\lib.rs')) }
        'crash-helper' { (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\oms\crash_test_helper.rs')) -and
                         (Select-String -LiteralPath (Join-Path $Root 'desktop\src\oms\Cargo.toml') -Pattern 'required-features = \["test-barrier"\]' -Quiet) }
        'hft-app' { (Select-String -LiteralPath (Join-Path $Root 'desktop\src\hft-app\Cargo.toml') -Pattern 'name = "hft-app"' -Quiet) -and
                    (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\hft-app\src\lib.rs')) }
        {$_ -in @('hft-app-bin', 'hft-app-app', 'hft-app-release')} {
            (Select-String -LiteralPath (Join-Path $Root 'desktop\src\hft-app\Cargo.toml') -Pattern 'name = "hft-app"' -Quiet) -and
            (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\hft-app\src\main.rs'))
        }
        'desktop-ui-lib' {
            (Select-String -LiteralPath (Join-Path $Root 'desktop\src\desktop-ui\Cargo.toml') -Pattern 'name = "desktop-ui"' -Quiet) -and
            (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\desktop-ui\src\lib.rs'))
        }
        {$_ -in @('desktop-ui-bin', 'desktop-ui-app', 'desktop-ui-release')} {
            (Select-String -LiteralPath (Join-Path $Root 'desktop\src\desktop-ui\Cargo.toml') -Pattern 'name = "desktop-ui"' -Quiet) -and
            (Test-Path -LiteralPath (Join-Path $Root 'desktop\src\desktop-ui\src\main.rs'))
        }
    }
    $manifestOk = (Select-String -LiteralPath (Join-Path $Lab 'Cargo.toml') -Pattern 'name = "tide-lab"' -Quiet) -and $targetOk
    $toolchain = $(if (Get-Command rustup.exe -ErrorAction SilentlyContinue) { (& rustup show active-toolchain 2>&1 | Select-Object -First 1) } else { 'UNKNOWN' })
    $rustcV = $(if (Get-Command rustc.exe -ErrorAction SilentlyContinue) { (& rustc --version 2>&1 | Select-Object -First 1) } else { 'MISSING' })
    if (-not $manifestOk -or "$toolchain" -notmatch 'windows-(gnu|msvc)' -or "$rustcV" -match 'MISSING') {
        Write-Evidence @{ status = 'VALIDATION_FAILED'; exit_code = 2; created_at = (Get-Date -Format o); cargo_started = $false;
            toolchain = "$toolchain".Trim(); rustc = "$rustcV".Trim(); resources_before = $before } $evidenceName
        exit 2
    }

    # --- admission: re-sample immediately before launch decision ---
    $before = Get-Resources
    $shortfalls = @()
    if ($before.FreePhysicalGB -lt $MinFreePhysicalGB) { $shortfalls += "FreePhysicalGB have=$($before.FreePhysicalGB) need=$MinFreePhysicalGB" }
    if ($before.FreeVirtualGB -lt $MinFreeVirtualGB) { $shortfalls += "FreeVirtualGB have=$($before.FreeVirtualGB) need=$MinFreeVirtualGB" }
    foreach ($d in @('C', 'E', $before.TempDrive)) {
        if ($before.DiskFreeGB[$d] -lt $MinDiskFreeGB) { $shortfalls += "DiskFreeGB[$d] have=$($before.DiskFreeGB[$d]) need=$MinDiskFreeGB" }
    }
    if ($before.ActiveCompilerProcesses.Count -gt 0) { $shortfalls += "ActiveCompilerProcesses=$($before.ActiveCompilerProcesses -join ',')" }
    if ($shortfalls.Count -gt 0) {
        $status = if ($before.FreePhysicalGB -lt $MinFreePhysicalGB) { 'BLOCKED_RAM' }
                  elseif ($before.FreeVirtualGB -lt $MinFreeVirtualGB) { 'BLOCKED_COMMIT' } else { 'BLOCKED_DISK_OR_COMPILER' }
        Write-Evidence @{ status = $status; exit_code = 4; created_at = (Get-Date -Format o); cargo_started = $false;
            admission = @{ min_free_physical_gb = $MinFreePhysicalGB; min_free_virtual_gb = $MinFreeVirtualGB; min_disk_free_gb = $MinDiskFreeGB; shortfalls = $shortfalls };
            resources_before = $before; fingerprints = $fingerBefore } $evidenceName
        exit 4
    }

    if ($isSimulated) {
        Write-Evidence @{ status = 'SIMULATED_ADMISSION_PASS_NO_LAUNCH'; exit_code = 8; created_at = (Get-Date -Format o); cargo_started = $false;
            simulated = $true; resources_before = $before; fingerprints = $fingerBefore } $evidenceName
        exit 8
    }

    # --- process-local toolchain env (no system PATH change) ---
    # The lab/agents binaries link with the MinGW-w64 GNU toolchain; force it so
    # the guarded build reproduces the CI artifact (msvc host lacks link.exe).
    if (Get-Command rustup.exe -ErrorAction SilentlyContinue) {
        $gnuToolchain = ((& rustup toolchain list 2>&1) -match 'x86_64-pc-windows-gnu') | Select-Object -First 1
        if ($gnuToolchain) { $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-gnu' }
    }
    if (-not (Get-Command gcc.exe -ErrorAction SilentlyContinue)) {
        foreach ($mingw in @('C:\msys64\mingw64\bin', 'C:\mingw64\bin', 'C:\ProgramData\chocolatey\lib\mingw\tools\install\mingw64\bin')) {
            if (Test-Path -LiteralPath (Join-Path $mingw 'gcc.exe')) { $env:PATH = "$mingw;" + $env:PATH; break }
        }
    }
    $env:CARGO_BUILD_JOBS = '1'
    $cargoArgs = switch ($Target) {
        'replay' { @('test', '--locked', '--offline', '-j', '1', '--test', 'replay', '--no-run', '--message-format=json') }
        'lib-tests' { @('test', '--locked', '--offline', '-j', '1', '--lib', '--no-run', '--message-format=json') }
        'app' { @('build', '--locked', '--offline', '-j', '1', '-p', 'tide-lab', '--bin', 'tide-lab', '--message-format=json') }
        'agents-app' { @('build', '--locked', '--offline', '-j', '1', '-p', 'tide-lab', '--bin', 'agents', '--message-format=json') }
        'core-types' { @('test', '--locked', '--offline', '-j', '1', '-p', 'core-types', '--lib', '--no-run', '--message-format=json') }
        'risk-engine' { @('test', '--locked', '--offline', '-j', '1', '-p', 'risk-engine', '--lib', '--no-run', '--message-format=json') }
        'market-data' { @('test', '--locked', '--offline', '-j', '1', '-p', 'market-data', '--lib', '--no-run', '--message-format=json') }
        'simulator' { @('test', '--locked', '--offline', '-j', '1', '-p', 'simulator', '--lib', '--no-run', '--message-format=json') }
        'event-journal' { @('test', '--locked', '--offline', '-j', '1', '-p', 'event-journal', '--lib', '--no-run', '--message-format=json') }
        'oms' { @('test', '--locked', '--offline', '-j', '1', '-p', 'oms', '--lib', '--no-run', '--message-format=json') }
        'crash-helper' { @('build', '--locked', '--offline', '-j', '1', '-p', 'oms', '--bin', 'crash_test_helper', '--features', 'test-barrier', '--message-format=json') }
        'hft-app' { @('test', '--locked', '--offline', '-j', '1', '-p', 'hft-app', '--no-run', '--message-format=json') }
        'hft-app-bin' { @('test', '--locked', '--offline', '-j', '1', '-p', 'hft-app', '--bin', 'hft-app', '--no-run', '--message-format=json') }
        'hft-app-app' { @('build', '--locked', '--offline', '-j', '1', '-p', 'hft-app', '--bin', 'hft-app', '--message-format=json') }
        'hft-app-release' { @('build', '--release', '--locked', '--offline', '-j', '1', '-p', 'hft-app', '--bin', 'hft-app', '--message-format=json') }
        'desktop-ui-lib' { @('test', '--locked', '--offline', '-j', '1', '-p', 'desktop-ui', '--lib', '--no-run', '--message-format=json') }
        'desktop-ui-bin' { @('test', '--locked', '--offline', '-j', '1', '-p', 'desktop-ui', '--bin', 'desktop-ui', '--no-run', '--message-format=json') }
        'desktop-ui-app' { @('build', '--locked', '--offline', '-j', '1', '-p', 'desktop-ui', '--bin', 'desktop-ui', '--message-format=json') }
        'desktop-ui-release' { @('build', '--release', '--locked', '--offline', '-j', '1', '-p', 'desktop-ui', '--bin', 'desktop-ui', '--message-format=json') }
    }
    $r = Invoke-Captured 'cargo.exe' $cargoArgs $WorkDir
    $cargoJsonPath = Join-Path $ReportDir $CargoJsonName
    if ($r.Stdout) { $r.Stdout | Set-Content -LiteralPath $cargoJsonPath -Encoding UTF8 }
    $after = Get-Resources
    $fingerAfter = Get-Fingerprints
    $targetAfterMB = Get-TargetSizeMB
    $quarantined = ($fingerBefore | ConvertTo-Json) -cne ($fingerAfter | ConvertTo-Json)
    $builtTargets = @(); $artifacts = @(); $buildFinished = $null
    $wantName = switch ($Target) { 'replay' { 'replay' } 'lib-tests' { 'tide_lab' } 'app' { 'tide-lab' } 'agents-app' { 'agents' } 'core-types' { 'core_types' } 'risk-engine' { 'risk_engine' } 'market-data' { 'market_data' } 'simulator' { 'simulator' } 'event-journal' { 'event_journal' } 'oms' { 'oms' } 'crash-helper' { 'crash_test_helper' } 'hft-app' { 'hft_app' } 'hft-app-bin' { 'hft-app' } 'hft-app-app' { 'hft-app' } 'hft-app-release' { 'hft-app' } 'desktop-ui-lib' { 'desktop_ui' } 'desktop-ui-bin' { 'desktop-ui' } 'desktop-ui-app' { 'desktop-ui' } 'desktop-ui-release' { 'desktop-ui' } }
    # Cargo target.test means the target supports testing. profile.test identifies
    # whether the executable that was just reported is a test harness.
    $wantTest = $cargoArgs[0] -eq 'test'
    if ($r.Stdout) {
        foreach ($line in ($r.Stdout -split "`n")) {
            if (-not $line.Trim()) { continue }
            try { $j = $line | ConvertFrom-Json } catch { continue }
            if ($j.reason -eq 'build-finished') { $buildFinished = [bool]$j.success }
            if ($j.reason -eq 'compiler-artifact') {
                $builtTargets += "$($j.package_id) target=$($j.target.name) test=$($j.target.test) exe=$($j.executable)"
                if ($j.target.name -eq $wantName -and $null -ne $j.profile.test -and $j.profile.test -eq $wantTest -and $j.executable) { $artifacts += $j.executable }
            }
        }
    }
    $status = if ($r.TimedOut) { 'BUILD_TIMEOUT' } elseif ($quarantined) { 'QUARANTINED_SOURCE_CHANGED' }
              elseif ($null -ne $r.ExitCode -and $r.ExitCode -ne 0) { 'BUILD_FAILED' }
              elseif ($null -eq $r.ExitCode -and $buildFinished -ne $true) { 'BUILD_FAILED' }
              elseif ($artifacts.Count -ne 1) { 'ARTIFACT_UNVERIFIED' } else { 'BUILD_PASSED' }
    $exit = if ($status -eq 'BUILD_PASSED') { 0 } elseif ($status -eq 'ARTIFACT_UNVERIFIED') { 5 } elseif ($status -eq 'QUARANTINED_SOURCE_CHANGED') { 6 } elseif ($null -ne $r.ExitCode) { $r.ExitCode } else { 1 }
    Write-Evidence @{ status = $status; exit_code = $exit; created_at = (Get-Date -Format o); cargo_started = $true;
        command = "cargo $($cargoArgs -join ' ')"; working_directory = $WorkDir
        cargo_exit_code = $r.ExitCode; cargo_build_finished_success = $buildFinished; timed_out = $r.TimedOut; kill_verified = $r.KillVerified; duration_seconds = $r.DurationSeconds
        sampled_peak_process_tree_mb = $r.SampledPeakProcessTreeMB
        toolchain = "$toolchain".Trim(); rustc = "$rustcV".Trim()
        resources_before = $before; resources_after = $after
        admission = @{ min_free_physical_gb = $MinFreePhysicalGB; min_free_virtual_gb = $MinFreeVirtualGB; min_disk_free_gb = $MinDiskFreeGB }
        target_dir_mb_before = $targetBeforeMB; target_dir_mb_after = $targetAfterMB
        built_targets = $builtTargets; artifacts = $artifacts; cargo_json = $cargoJsonPath
        stderr_tail = $(if ($r.Stderr) { ($r.Stderr -split "`n" | Select-Object -Last 20) -join "`n" } else { '' })
        fingerprints_before = $fingerBefore; fingerprints_after = $fingerAfter; source_changed_during_build = $quarantined } $evidenceName
    exit $exit
} finally {
    if ($lockStream) { $lockStream.Dispose() }
    # Lock file intentionally not deleted: deleting could unlink a successor's file.
}
