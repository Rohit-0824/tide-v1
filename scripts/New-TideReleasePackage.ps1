[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+(?:-[0-9A-Za-z](?:[0-9A-Za-z.-]*[0-9A-Za-z])?)?$')][string]$Version,
    [Parameter(Mandatory)][string]$DesktopReceipt,
    [Parameter(Mandatory)][string]$CliReceipt,
    [Parameter(Mandatory)][string]$TestLog
)

$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path

function Get-ReleaseSha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-VerifiedReleaseArtifact([string]$Repository, [string]$ReceiptPath, [string]$Package) {
    if ($Package -notin @('desktop-ui', 'hft-app')) { throw 'Unknown release binary.' }
    $receipt = Get-Content -LiteralPath $ReceiptPath -Raw | ConvertFrom-Json
    $command = "cargo build --release --locked --offline -j 1 -p $Package --bin $Package --message-format=json"
    if ($receipt.status -cne 'BUILD_PASSED' -or $receipt.exit_code -ne 0 -or
        $receipt.cargo_started -ne $true -or $receipt.cargo_exit_code -ne 0 -or
        $receipt.cargo_build_finished_success -ne $true -or $receipt.source_changed_during_build -ne $false -or
        $receipt.probe_only -or $receipt.simulated -or $receipt.command -cne $command) {
        throw "Receipt is not a successful guarded release build for $Package."
    }
    $desktop = Join-Path $Repository 'desktop'
    if ([IO.Path]::GetFullPath($receipt.working_directory) -ne [IO.Path]::GetFullPath($desktop)) {
        throw 'Receipt build directory mismatch.'
    }
    $lockPath = Join-Path $desktop 'Cargo.lock'
    if ($receipt.cargo_lock_sha256 -cne (Get-ReleaseSha256 $lockPath)) { throw 'Release lockfile changed.' }
    $before = @($receipt.fingerprints_before.PSObject.Properties)
    $after = @($receipt.fingerprints_after.PSObject.Properties)
    if ($before.Count -eq 0 -or $before.Count -ne $after.Count -or
        'desktop\Cargo.toml' -notin $before.Name -or 'desktop\Cargo.lock' -notin $before.Name) {
        throw 'Incomplete release input fingerprints.'
    }
    foreach ($entry in $before) {
        $normalized = $entry.Name.Replace('/', '\')
        if ($normalized -notmatch '^(desktop\\(?:Cargo\.(?:toml|lock)|src\\.+)|lab\\(?:Cargo\.toml|build\.rs|src\\.+|fixtures\\rounds\.csv))$' -or
            $normalized -match '(?:^|\\)\.\.(?:\\|$)' -or $normalized -match '(?:^|\\)(?:\.env[^\\]*|credentials[^\\]*|secrets[^\\]*)(?:\\|$)') {
            throw 'Unexpected release input path.'
        }
        $file = Join-Path $Repository $normalized
        $other = $receipt.fingerprints_after.PSObject.Properties[$entry.Name]
        if ($null -eq $other -or $entry.Value -cne $other.Value -or
            -not (Test-Path -LiteralPath $file -PathType Leaf) -or (Get-ReleaseSha256 $file) -cne $entry.Value) {
            throw "Release input changed: $normalized"
        }
    }
    $artifacts = @($receipt.artifacts)
    $expected = [IO.Path]::GetFullPath((Join-Path $desktop "target\release\$Package.exe"))
    if ($artifacts.Count -ne 1 -or [IO.Path]::GetFullPath($artifacts[0]) -ne $expected -or
        -not (Test-Path -LiteralPath $expected -PathType Leaf)) { throw 'Unexpected release artifact.' }
    $hashRecord = $receipt.artifact_sha256.PSObject.Properties[[string]$artifacts[0]]
    $hash = Get-ReleaseSha256 $expected
    if ($null -eq $hashRecord -or $hashRecord.Value -cne $hash) { throw 'Release artifact checksum changed.' }
    [pscustomobject]@{ path = $expected; sha256 = $hash; receipt_sha256 = Get-ReleaseSha256 $ReceiptPath; revision = $receipt.revision }
}

$lockDir = Join-Path $Root '.tmp'
New-Item -ItemType Directory -Path $lockDir -Force | Out-Null
$lock = [IO.File]::Open((Join-Path $lockDir '.tide-heavy.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
try {
    $desktopArtifact = Get-VerifiedReleaseArtifact $Root $DesktopReceipt 'desktop-ui'
    $cliArtifact = Get-VerifiedReleaseArtifact $Root $CliReceipt 'hft-app'
    $revision = (& git -C $Root rev-parse --short HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $desktopArtifact.revision -cne $revision -or $cliArtifact.revision -cne $revision) {
        throw 'Release receipt revision mismatch.'
    }
    $testLogPath = (Resolve-Path -LiteralPath $TestLog).Path
    $allowedLogRoot = (Join-Path $Root 'reports') + [IO.Path]::DirectorySeparatorChar
    if (-not $testLogPath.StartsWith($allowedLogRoot, [StringComparison]::OrdinalIgnoreCase) -or
        -not (Test-Path -LiteralPath $testLogPath -PathType Leaf) -or
        [IO.Path]::GetExtension($testLogPath) -ne '.txt') { throw 'Use an approved local release test log under reports.' }
    $files = [ordered]@{
        'desktop-ui.exe' = $desktopArtifact.path
        'hft-app.exe' = $cliArtifact.path
        'Cargo.lock' = Join-Path $Root 'desktop\Cargo.lock'
        'operator-guide.md' = Join-Path $PSScriptRoot 'release\operator-guide.md'
        'test-log.txt' = $testLogPath
    }
    $bytes = ($files.Values | ForEach-Object { (Get-Item -LiteralPath $_).Length } | Measure-Object -Sum).Sum
    $targetDrive = [IO.Path]::GetPathRoot($Root).Substring(0, 1)
    $tempDrive = [IO.Path]::GetPathRoot($env:TEMP).Substring(0, 1)
    foreach ($drive in @('C', $targetDrive, $tempDrive) | Sort-Object -Unique) {
        $reserve = 2GB + $(if ($drive -eq $targetDrive) { $bytes } else { 0 })
        if ((Get-PSDrive -Name $drive).Free -lt $reserve) { throw "Package disk reserve denied on $drive." }
    }
    $candidate = Join-Path $lockDir ("Tide-$Version-candidate-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $candidate | Out-Null
    $entries = @()
    foreach ($name in $files.Keys) {
        $destination = Join-Path $candidate $name
        $sourceHash = Get-ReleaseSha256 $files[$name]
        Copy-Item -LiteralPath $files[$name] -Destination $destination
        $hash = Get-ReleaseSha256 $destination
        if ($hash -cne $sourceHash) { throw "Package copy checksum mismatch: $name" }
        $entries += [ordered]@{ name = $name; sha256 = $hash }
    }
    if (($entries | Where-Object name -eq 'desktop-ui.exe').sha256 -cne $desktopArtifact.sha256 -or
        ($entries | Where-Object name -eq 'hft-app.exe').sha256 -cne $cliArtifact.sha256) { throw 'Release executable changed while packaging.' }
    $manifest = [ordered]@{
        schema = 1; version = $Version; classification = 'SIMULATION_ONLY'; revision = $revision
        desktop_build_receipt_sha256 = $desktopArtifact.receipt_sha256
        cli_build_receipt_sha256 = $cliArtifact.receipt_sha256
        files = $entries
    }
    $utf8 = [Text.UTF8Encoding]::new($false)
    $manifestFile = Join-Path $candidate 'payload-manifest.json'
    [IO.File]::WriteAllText($manifestFile, ($manifest | ConvertTo-Json -Depth 5), $utf8)
    $manifestHash = Get-ReleaseSha256 $manifestFile
    $template = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'release\Install-Tide.ps1.in'))
    if ([regex]::Matches($template, '__TIDE_MANIFEST_SHA256__').Count -ne 1) { throw 'Installer manifest binding marker is invalid.' }
    $installerPath = Join-Path $candidate 'Install-Tide.ps1'
    [IO.File]::WriteAllText($installerPath, $template.Replace('__TIDE_MANIFEST_SHA256__', $manifestHash), $utf8)
    [pscustomobject]@{ status = 'UNSIGNED_CANDIDATE'; package_path = $candidate; manifest_sha256 = $manifestHash; installer_path = $installerPath; installer_sha256 = Get-ReleaseSha256 $installerPath } | ConvertTo-Json
} finally {
    $lock.Dispose()
}
