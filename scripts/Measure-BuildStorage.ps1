[CmdletBinding()]
param(
    [string]$ProjectRoot = (Split-Path -Parent $PSScriptRoot),
    [string]$TargetDir = '',
    [string]$EvidenceDir = '',
    [string]$BaselineFile = '',
    [string]$Output = '',
    [long]$CandidateMinBytes = 1048576
)

$ErrorActionPreference = 'Stop'

function Get-RelativePath([string]$Path, [string]$Base) {
    $fullPath = [IO.Path]::GetFullPath($Path)
    $fullBase = [IO.Path]::GetFullPath($Base).TrimEnd('\')
    if ($fullPath.StartsWith($fullBase + '\', [StringComparison]::OrdinalIgnoreCase)) {
        return $fullPath.Substring($fullBase.Length + 1)
    }
    return $fullPath
}

function Get-FreeBytes([string]$Name) {
    try {
        return [int64](Get-PSDrive -Name $Name -ErrorAction Stop).Free
    } catch {
        return $null
    }
}

function Find-EvidenceReferences([string[]]$Terms, [object[]]$EvidenceFiles) {
    $hits = @()
    foreach ($file in $EvidenceFiles) {
        try {
            if ($file.Length -gt 5MB) { continue }
            $text = [IO.File]::ReadAllText($file.FullName)
            foreach ($term in $Terms) {
                if ($term -and $text.IndexOf($term, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                    $hits += $file.FullName
                    break
                }
            }
        } catch {
            # An unreadable evidence file is reported by omission, not by failing the inventory.
        }
    }
    return @($hits)
}

$ProjectRoot = [IO.Path]::GetFullPath($ProjectRoot)
if ([string]::IsNullOrWhiteSpace($TargetDir)) {
    $TargetDir = Join-Path $ProjectRoot 'desktop\target'
}
$TargetDir = [IO.Path]::GetFullPath($TargetDir)
if ([string]::IsNullOrWhiteSpace($EvidenceDir)) {
    $EvidenceDir = Join-Path $ProjectRoot 'reports'
}
$EvidenceDir = [IO.Path]::GetFullPath($EvidenceDir)

if (-not (Test-Path -LiteralPath $TargetDir -PathType Container)) {
    throw "Target directory not found: $TargetDir"
}

$allFiles = @(Get-ChildItem -LiteralPath $TargetDir -Recurse -Force -File -ErrorAction SilentlyContinue)
$totalBytes = [int64](($allFiles | Measure-Object Length -Sum).Sum)
if ($null -eq $totalBytes) { $totalBytes = 0 }

$debugDir = Join-Path $TargetDir 'debug'
$rootExes = @()
if (Test-Path -LiteralPath $debugDir -PathType Container) {
    $rootExes = @(Get-ChildItem -LiteralPath $debugDir -File -Filter '*.exe' -ErrorAction SilentlyContinue)
}

$evidenceFiles = @()
if (Test-Path -LiteralPath $EvidenceDir -PathType Container) {
    $evidenceFiles = @(Get-ChildItem -LiteralPath $EvidenceDir -Recurse -Force -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -in @('.json', '.jsonl', '.txt', '.md') })
}

$rootByHash = @{}
foreach ($exe in $rootExes) {
    $hash = (Get-FileHash -LiteralPath $exe.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    if (-not $rootByHash.ContainsKey($hash)) { $rootByHash[$hash] = @() }
    $rootByHash[$hash] += $exe.FullName
}

$artifacts = @()
foreach ($exe in $rootExes) {
    $hash = (Get-FileHash -LiteralPath $exe.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $relative = Get-RelativePath $exe.FullName $ProjectRoot
    $terms = @($exe.Name, $hash, $relative.Replace('\', '/'), $exe.FullName)
    $artifacts += [ordered]@{
        kind = 'required-root'
        path = $exe.FullName
        relative_path = $relative
        bytes = [int64]$exe.Length
        sha256 = $hash
        evidence_references = @(Find-EvidenceReferences $terms $evidenceFiles)
    }
}

$buildRoot = Join-Path $debugDir 'build'
if (Test-Path -LiteralPath $buildRoot -PathType Container) {
    $nestedExes = @(Get-ChildItem -LiteralPath $buildRoot -Recurse -Force -File -Filter '*.exe' -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '\\out\\[^\\]+\.exe$' })
    foreach ($exe in $nestedExes) {
        $hash = (Get-FileHash -LiteralPath $exe.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $isCurrent = $rootByHash.ContainsKey($hash)
        $isBuildTool = $exe.Name -like 'build_script*'
        $kind = if ($isCurrent) { 'required-current-copy' }
                elseif ($isBuildTool) { 'required-build-tool' }
                elseif ($exe.Length -ge $CandidateMinBytes) { 'superseded-candidate' }
                else { 'generated-small' }
        $relative = Get-RelativePath $exe.FullName $ProjectRoot
        $terms = @($exe.Name, $hash, $relative.Replace('\', '/'), $exe.FullName)
        $refs = if ($isBuildTool) { @() } else { @(Find-EvidenceReferences $terms $evidenceFiles) }
        $artifacts += [ordered]@{
            kind = $kind
            path = $exe.FullName
            relative_path = $relative
            bytes = [int64]$exe.Length
            sha256 = $hash
            matches_root = @($rootByHash[$hash])
            evidence_references = $refs
            evidence_dependent = ($refs.Count -gt 0)
        }
    }
}

$artifacts = @($artifacts | Sort-Object kind, path)
$candidateArtifacts = @($artifacts | Where-Object { $_.kind -eq 'superseded-candidate' })
$candidateBytes = [int64]0
foreach ($candidate in $candidateArtifacts) {
    $candidateBytes += [int64]$candidate.bytes
}

$areaTotals = @{}
foreach ($file in $allFiles) {
    $relative = Get-RelativePath $file.FullName $TargetDir
    $parts = $relative -split '\\'
    $area = if ($parts.Count -gt 0) { $parts[0] } else { '(root)' }
    if (-not $areaTotals.ContainsKey($area)) {
        $areaTotals[$area] = [ordered]@{ bytes = [int64]0; files = 0 }
    }
    $areaTotals[$area].bytes += [int64]$file.Length
    $areaTotals[$area].files += 1
}

$drives = [ordered]@{ C = Get-FreeBytes 'C'; E = Get-FreeBytes 'E' }
$tempPath = $env:TEMP
if ($tempPath) {
    $tempDrive = [IO.Path]::GetPathRoot($tempPath).Substring(0, 1)
    $drives[$tempDrive] = Get-FreeBytes $tempDrive
}

$report = [ordered]@{
    generated_at = (Get-Date -Format o)
    project_root = $ProjectRoot
    target_dir = $TargetDir
    total_generated_bytes = $totalBytes
    total_generated_files = $allFiles.Count
    area_totals = $areaTotals
    required_root_executables = @($artifacts | Where-Object { $_.kind -eq 'required-root' })
    current_build_copies = @($artifacts | Where-Object { $_.kind -eq 'required-current-copy' })
    superseded_candidates = $candidateArtifacts
    superseded_candidate_count = $candidateArtifacts.Count
    superseded_candidate_bytes = $candidateBytes
    required_build_tools = @($artifacts | Where-Object { $_.kind -eq 'required-build-tool' })
    other_generated_executables = @($artifacts | Where-Object { $_.kind -eq 'generated-small' })
    drive_free_bytes = $drives
    evidence_files_scanned = $evidenceFiles.Count
}

if ($BaselineFile) {
    if (-not (Test-Path -LiteralPath $BaselineFile -PathType Leaf)) {
        throw "Baseline file not found: $BaselineFile"
    }
    $baseline = Get-Content -LiteralPath $BaselineFile -Raw | ConvertFrom-Json
    $report.baseline = [ordered]@{
        path = [IO.Path]::GetFullPath($BaselineFile)
        generated_at = $baseline.generated_at
        total_delta_bytes = [int64]($totalBytes - [int64]$baseline.total_generated_bytes)
        candidate_delta_bytes = [int64]($candidateBytes - [int64]$baseline.superseded_candidate_bytes)
        candidate_count_delta = [int64]($candidateArtifacts.Count - [int64]$baseline.superseded_candidate_count)
        e_free_delta_bytes = if ($null -ne $drives.E -and $null -ne $baseline.drive_free_bytes.E) {
            [int64]($drives.E - [int64]$baseline.drive_free_bytes.E)
        } else { $null }
    }
}

$json = $report | ConvertTo-Json -Depth 8
if ($Output) {
    $outputPath = [IO.Path]::GetFullPath($Output)
    $parent = Split-Path -Parent $outputPath
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    $tempOutput = "$outputPath.tmp-$([Guid]::NewGuid().ToString('N'))"
    try {
        [IO.File]::WriteAllText($tempOutput, $json + "`n", [Text.UTF8Encoding]::new($false))
        Move-Item -LiteralPath $tempOutput -Destination $outputPath -Force
    } finally {
        if (Test-Path -LiteralPath $tempOutput) { Remove-Item -LiteralPath $tempOutput -Force }
    }
} else {
    $json
}
