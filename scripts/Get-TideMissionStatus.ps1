<#
.SYNOPSIS
    Reports compact Tide mission, checkpoint sync, Git, and local cloud-artifact status.
.DESCRIPTION
    Checks byte-for-byte sync between EXECUTION_STATE.json and
    reports/master/EXECUTION_STATE.json, reads active Git branch/HEAD/dirty count,
    counts indexed local artifacts under Cloud-Artifacts, and optionally queries
    GitHub remote PRs/main SHA with -CheckRemote.
#>
[CmdletBinding()]
param(
    [string]$RepoPath = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$ArchiveRoot = 'E:\Tide-Workspace\Cloud-Artifacts',
    [string]$Repository = 'Rohit-0824/tide-v1',
    [switch]$CheckRemote
)

$ErrorActionPreference = 'Stop'

function Get-Sha256Lower([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$resolved = [IO.Path]::GetFullPath($RepoPath)
$branch = (& git -C $resolved rev-parse --abbrev-ref HEAD).Trim()
$head = (& git -C $resolved rev-parse HEAD).Trim()
$dirtyCount = @(& git -C $resolved status --porcelain).Count

$rootState = Join-Path $resolved 'EXECUTION_STATE.json'
$masterState = Join-Path $resolved 'reports\master\EXECUTION_STATE.json'
$rootExists = Test-Path -LiteralPath $rootState -PathType Leaf
$masterExists = Test-Path -LiteralPath $masterState -PathType Leaf
$rootHash = if ($rootExists) { Get-Sha256Lower $rootState } else { $null }
$masterHash = if ($masterExists) { Get-Sha256Lower $masterState } else { $null }
$synced = ($rootExists -and $masterExists -and ($rootHash -ceq $masterHash))

$missionSummary = $null
if ($rootExists) {
    $st = Get-Content -LiteralPath $rootState -Raw | ConvertFrom-Json
    $missionSummary = [pscustomobject]@{
        mission = [string]$st.mission
        updated = [string]$st.updated
        revision = [string]$st.revision
        working_tree = [string]$st.working_tree
    }
}

$indexPath = Join-Path $ArchiveRoot 'manifests\artifact-archive-index.json'
$indexedCount = 0
if (Test-Path -LiteralPath $indexPath -PathType Leaf) {
    $parsedIndex = Get-Content -LiteralPath $indexPath -Raw | ConvertFrom-Json
    $indexedCount = @($parsedIndex).Count
}

$remoteInfo = $null
if ($CheckRemote -and (Get-Command gh -ErrorAction SilentlyContinue)) {
    $mainSha = (& gh api "/repos/$Repository/git/ref/heads/main" --jq '.object.sha' 2>$null)
    $prsRaw = (& gh pr list -R $Repository --state open --json number,title,headRefName 2>$null)
    $openPrs = if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($prsRaw)) { $prsRaw | ConvertFrom-Json } else { @() }
    $remoteInfo = [pscustomobject]@{
        repository = $Repository
        main_sha = if ($mainSha) { $mainSha.Trim() } else { 'UNAVAILABLE' }
        open_prs = @($openPrs)
    }
}

[pscustomobject]@{
    repo_path = $resolved
    branch = $branch
    head = $head
    dirty_entries = $dirtyCount
    execution_state_synced = $synced
    execution_state_root_sha256 = $rootHash
    execution_state_master_sha256 = $masterHash
    checkpoint = $missionSummary
    local_cloud_artifacts_indexed = $indexedCount
    artifact_index_path = $indexPath
    remote = $remoteInfo
} | ConvertTo-Json -Depth 6
exit 0
