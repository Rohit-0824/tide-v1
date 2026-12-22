<#
.SYNOPSIS
    Idempotent GitHub Actions artifact downloader and local archive indexer for Tide.
.DESCRIPTION
    Enumerates available (non-expired) artifacts from Rohit-0824/tide-v1 via the
    authenticated gh CLI (never exposing tokens), checks free disk space before
    downloading, skips already-indexed verified artifacts, distinguishes GitHub
    artifact-wrapper sizes from inner file SHA-256 checksums, and updates
    <ArchiveRoot>\manifests\artifact-archive-index.json.
#>
[CmdletBinding()]
param(
    [string]$Repository = 'Rohit-0824/tide-v1',
    [string]$ArchiveRoot = 'E:\Tide-Workspace\Cloud-Artifacts',
    [long[]]$RunIds = @(),
    [double]$MinFreeDiskGB = 2.0,
    [switch]$ListOnly,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

function Get-Sha256Lower([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
    throw 'GitHub CLI (gh) is required but not found on PATH.'
}

$driveRoot = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($ArchiveRoot))
$driveInfo = Get-PSDrive -Name ($driveRoot.TrimEnd(':\')) -ErrorAction SilentlyContinue
if ($null -eq $driveInfo) {
    throw "Could not determine free disk space for drive $driveRoot."
}
$freeGB = [math]::Round($driveInfo.Free / 1GB, 2)
if (-not $ListOnly -and $freeGB -lt $MinFreeDiskGB) {
    throw "Insufficient free disk space on ${driveRoot}: ${freeGB} GB < ${MinFreeDiskGB} GB minimum."
}

$rawJson = & gh api "/repos/$Repository/actions/artifacts?per_page=100"
if ($LASTEXITCODE -ne 0) {
    throw "Failed to enumerate GitHub Actions artifacts for $Repository (check gh auth status)."
}
$payload = $rawJson | ConvertFrom-Json
$allArtifacts = @($payload.artifacts | Where-Object { -not $_.expired })
if ($RunIds.Count -gt 0) {
    $allArtifacts = @($allArtifacts | Where-Object { $RunIds -contains [long]$_.workflow_run.id })
}

$totalWrapperBytes = ($allArtifacts | Measure-Object -Property size_in_bytes -Sum).Sum
if ($null -eq $totalWrapperBytes) { $totalWrapperBytes = 0 }

if ($ListOnly) {
    [pscustomobject]@{
        repository = $Repository
        archive_root = $ArchiveRoot
        free_disk_gb = $freeGB
        live_artifact_count = $allArtifacts.Count
        total_wrapper_bytes = [long]$totalWrapperBytes
        artifacts = @($allArtifacts | ForEach-Object {
            [pscustomobject]@{
                artifact_id = [long]$_.id
                name = [string]$_.name
                run_id = [long]$_.workflow_run.id
                git_sha = [string]$_.workflow_run.head_sha
                branch = [string]$_.workflow_run.head_branch
                wrapper_size_bytes = [long]$_.size_in_bytes
                expires_at = [string]$_.expires_at
            }
        })
    } | ConvertTo-Json -Depth 5
    exit 0
}

$manifestsDir = Join-Path $ArchiveRoot 'manifests'
$ciRunsDir = Join-Path $ArchiveRoot 'ci-runs'
New-Item -ItemType Directory -Path $manifestsDir -Force | Out-Null
New-Item -ItemType Directory -Path $ciRunsDir -Force | Out-Null

$indexPath = Join-Path $manifestsDir 'artifact-archive-index.json'
$existing = @()
if (Test-Path -LiteralPath $indexPath -PathType Leaf) {
    $parsed = Get-Content -LiteralPath $indexPath -Raw | ConvertFrom-Json
    $existing = @($parsed)
}
$byId = @{}
foreach ($entry in $existing) {
    $byId[[string]$entry.artifact_id] = $entry
}

$downloaded = 0
$skipped = 0
$failed = @()

foreach ($art in $allArtifacts) {
    $idStr = [string]$art.id
    $runId = [long]$art.workflow_run.id
    $sha = [string]$art.workflow_run.head_sha
    $sha8 = if ($sha.Length -ge 8) { $sha.Substring(0, 8) } else { $sha }
    $targetDir = Join-Path $ciRunsDir ("run-$runId-$sha8\" + $art.name)

    if (-not $Force -and $byId.ContainsKey($idStr) -and (Test-Path -LiteralPath $targetDir -PathType Container)) {
        $prevFiles = @($byId[$idStr].files)
        $allPresent = $prevFiles.Count -gt 0
        foreach ($pf in $prevFiles) {
            if (-not (Test-Path -LiteralPath (Join-Path $targetDir $pf.rel) -PathType Leaf)) {
                $allPresent = $false
                break
            }
        }
        if ($allPresent) {
            $skipped++
            continue
        }
    }

    if (Test-Path -LiteralPath $targetDir) {
        if ($Force) {
            Remove-Item -LiteralPath $targetDir -Recurse -Force
        }
    }
    New-Item -ItemType Directory -Path $targetDir -Force | Out-Null

    try {
        & gh run download $runId -R $Repository -n $art.name -D $targetDir
        if ($LASTEXITCODE -ne 0) {
            throw "gh run download exited $LASTEXITCODE"
        }
        $files = @(Get-ChildItem -LiteralPath $targetDir -Recurse -File | Sort-Object FullName | ForEach-Object {
            $rel = $_.FullName.Substring($targetDir.Length).TrimStart('\')
            [pscustomobject]@{
                rel = $rel
                bytes = [long]$_.Length
                sha256 = Get-Sha256Lower $_.FullName
            }
        })
        $byId[$idStr] = [pscustomobject]@{
            artifact_id = [long]$art.id
            name = [string]$art.name
            run_id = $runId
            git_sha = $sha
            branch = [string]$art.workflow_run.head_branch
            wrapper_size_bytes = [long]$art.size_in_bytes
            expires_at = [string]$art.expires_at
            local_dir = $targetDir
            files = $files
        }
        $downloaded++
    } catch {
        $failed += [pscustomobject]@{
            artifact_id = [long]$art.id
            name = [string]$art.name
            run_id = $runId
            error = $_.Exception.Message
        }
    }
}

$updatedIndex = @($byId.Values | Sort-Object -Property @{ Expression = { [long]$_.run_id }; Descending = $true }, @{ Expression = { [long]$_.artifact_id }; Descending = $true })
$updatedIndex | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $indexPath -Encoding UTF8

[pscustomobject]@{
    status = if ($failed.Count -eq 0) { 'SYNC_COMPLETE' } else { 'PARTIAL_FAILURE' }
    repository = $Repository
    archive_root = $ArchiveRoot
    free_disk_gb = $freeGB
    live_artifact_count = $allArtifacts.Count
    downloaded = $downloaded
    skipped_verified = $skipped
    failed = $failed
    index_path = $indexPath
    total_indexed = $updatedIndex.Count
} | ConvertTo-Json -Depth 5

if ($failed.Count -gt 0) { exit 2 }
exit 0
