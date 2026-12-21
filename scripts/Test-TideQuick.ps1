[CmdletBinding()]
param([switch]$FailureProbe)
$ErrorActionPreference = 'Continue'
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$Agents = Join-Path $Root 'agents'
$ReportDir = Join-Path $Root 'reports\t00a'
New-Item -ItemType Directory -Path $ReportDir -Force | Out-Null

$candidates = @(
    $env:TIDE_PYTHON,
    'C:\Users\syroh\AppData\Local\Programs\Python\Python311\python.exe'
)
$cmd = Get-Command python.exe -ErrorAction SilentlyContinue
if ($cmd) { $candidates += $cmd.Source }
$Python = @($candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1)
if (-not $Python) { Write-Output 'FAIL no Python interpreter found'; exit 2 }
$Python = [string]$Python[0]
$Version = (& $Python --version 2>&1 | Select-Object -First 1)

function Invoke-TideTests {
    param([string]$WorkDir, [string[]]$TestArgs, [int]$Expected, [string]$Mode)
    $stamp = Get-Date -Format 'yyyy-MM-ddTHH:mm:sszzz'
    $out = Join-Path $env:TEMP ("tidequick-out-" + [guid]::NewGuid().ToString('N') + ".txt")
    $err = Join-Path $env:TEMP ("tidequick-err-" + [guid]::NewGuid().ToString('N') + ".txt")
    $psiArgs = @('-S', '-B', '-m', 'unittest', '-v') + $TestArgs
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $Python -ArgumentList $psiArgs -WorkingDirectory $WorkDir -RedirectStandardOutput $out -RedirectStandardError $err -NoNewWindow -Wait -PassThru
    $code = $proc.ExitCode
    $sw.Stop()
    $errText = if (Test-Path -LiteralPath $err) { Get-Content -LiteralPath $err -Raw } else { '' }
    $outText = if (Test-Path -LiteralPath $out) { Get-Content -LiteralPath $out -Raw } else { '' }
    Remove-Item -LiteralPath $out, $err -Force -ErrorAction SilentlyContinue
    $ran = 0
    if ($errText -match 'Ran (\d+) tests?') { $ran = [int]$Matches[1] }
    $okCount = ([regex]::Matches($errText, '(?m)^test_\S+ \(.+\) \.\.\. ok\r?$')).Count
    $verdict = if ($code -eq 0 -and $ran -eq $Expected -and $okCount -eq $Expected -and $errText -notmatch 'FAILED') { 'PASS' } else { 'FAIL' }
    $fingerprints = @()
    foreach ($rel in @('agents\test_evaluate.py', 'agents\evaluate.py', 'agents\demo.py')) {
        $p = Join-Path $Root $rel
        if (Test-Path -LiteralPath $p) { $fingerprints += "$rel $((Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash.ToLowerInvariant())" }
    }
    $evidence = @(
        "mode=$Mode timestamp=$stamp verdict=$verdict exit=$code ran=$ran expected=$Expected ok=$okCount duration_ms=$($sw.ElapsedMilliseconds)",
        "project_root=$Root workdir=$WorkDir python=$Python version=$Version",
        "args=$($TestArgs -join ' ')",
        "fingerprints:",
        ($fingerprints -join "`n"),
        "stdout:",
        $outText,
        "stderr:",
        $errText
    ) -join "`n"
    $name = if ($Mode -eq 'failure-probe') { 'quick-probe-latest.txt' } else { 'quick-latest.txt' }
    $evidence | Set-Content -LiteralPath (Join-Path $ReportDir $name) -Encoding UTF8
    Write-Output $evidence
    if ($verdict -eq 'PASS') { exit 0 }
    if ($code -ne 0) { exit $code }
    exit 1
}

if ($FailureProbe) {
    $probeDir = Join-Path $env:TEMP ("tidequick-probe-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $probeDir -Force | Out-Null
    try {
        Set-Content -LiteralPath (Join-Path $probeDir 'test_probe.py') -Encoding ASCII -Value @(
            'import unittest',
            'class TestProbe(unittest.TestCase):',
            '    def test_controlled_failure(self):',
            '        self.assertTrue(False, "controlled failure probe")'
        )
        Invoke-TideTests -WorkDir $probeDir -TestArgs @('test_probe') -Expected 1 -Mode 'failure-probe'
    } finally {
        Remove-Item -LiteralPath $probeDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    exit 1
}

Invoke-TideTests -WorkDir $Agents -Expected 2 -Mode 'quick' -TestArgs @(
    'test_evaluate.TestPeriods.test_win_is_not_return',
    'test_evaluate.TestPeriods.test_zero_trades'
)
