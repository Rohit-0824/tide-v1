<#
.SYNOPSIS
    Non-destructive fast-forward synchronization for the active clean Tide Git clone.
.DESCRIPTION
    Refuses to operate on the preserved original E:\Tide-Workspace\Tide directory,
    refuses dirty worktrees, fetches from origin, and fast-forwards only when clean.
    Never resets, cleans, rebases, or force-pushes.
#>
[CmdletBinding()]
param(
    [string]$RepoPath = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path,
    [string]$Branch = 'main',
    [string]$Remote = 'origin',
    [switch]$DryRun,
    [switch]$FetchOnly
)

$ErrorActionPreference = 'Stop'

function Fail-Sync([string]$Message, [int]$Code = 1) {
    [pscustomobject]@{
        status = 'FAILED'
        reason = $Message
        repo_path = $RepoPath
        branch = $Branch
    } | ConvertTo-Json -Depth 4
    exit $Code
}

$resolved = [IO.Path]::GetFullPath($RepoPath).TrimEnd('\')
if ($resolved -match '(?i)\\Tide$' -or $resolved -match '(?i)\\tide-v1-integration$') {
    Fail-Sync "Refusing to sync preserved directory: $resolved. Use the clean clone (e.g. E:\Tide-Workspace\tide-v1-pr6)." 2
}
if (-not (Test-Path -LiteralPath (Join-Path $resolved '.git'))) {
    Fail-Sync "Path is not a Git repository: $resolved" 2
}

$currentBranch = (& git -C $resolved rev-parse --abbrev-ref HEAD).Trim()
if ($LASTEXITCODE -ne 0) { Fail-Sync 'Failed to inspect current Git branch.' 3 }

$headBefore = (& git -C $resolved rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0) { Fail-Sync 'Failed to read current HEAD commit.' 3 }

$porcelain = @(& git -C $resolved status --porcelain)
if ($LASTEXITCODE -ne 0) { Fail-Sync 'Failed to read Git working tree status.' 3 }
if ($porcelain.Count -gt 0) {
    Fail-Sync "Working tree is dirty ($($porcelain.Count) entries). Refusing to overwrite or pull into dirty tree." 4
}

$remoteUrl = (& git -C $resolved remote get-url $Remote 2>$null)
if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($remoteUrl)) {
    Fail-Sync "Remote '$Remote' is not configured." 5
}

$result = [ordered]@{
    status = 'DRY_RUN'
    repo_path = $resolved
    remote = $Remote
    remote_url = ($remoteUrl.Trim() -replace 'https://[^@]+@', 'https://***@')
    current_branch = $currentBranch
    target_branch = $Branch
    head_before = $headBefore
    head_after = $headBefore
    action = 'none'
    dry_run = [bool]$DryRun
}

if ($DryRun) {
    $result.action = if ($FetchOnly) { "would git fetch $Remote $Branch" } else { "would git fetch $Remote $Branch and fast-forward if on $Branch" }
    $result | ConvertTo-Json -Depth 4
    exit 0
}

& git -C $resolved fetch --prune $Remote $Branch
if ($LASTEXITCODE -ne 0) { Fail-Sync "git fetch failed for $Remote/$Branch." 6 }

$remoteRef = "$Remote/$Branch"
$remoteHead = (& git -C $resolved rev-parse $remoteRef).Trim()
if ($LASTEXITCODE -ne 0) { Fail-Sync "Could not resolve $remoteRef after fetch." 6 }
$result['remote_head'] = $remoteHead

if ($FetchOnly) {
    $result.status = 'FETCHED'
    $result.action = 'fetch_only'
    $result | ConvertTo-Json -Depth 4
    exit 0
}

if ($currentBranch -cne $Branch) {
    $result.status = 'SKIPPED_DIFFERENT_BRANCH'
    $result.action = "fetched $remoteRef; stayed on branch '$currentBranch' (use fast-forward merge manually if desired)"
    $result | ConvertTo-Json -Depth 4
    exit 0
}

if ($headBefore -ceq $remoteHead) {
    $result.status = 'UP_TO_DATE'
    $result.action = 'already_at_remote_head'
    $result | ConvertTo-Json -Depth 4
    exit 0
}

& git -C $resolved merge-base --is-ancestor $headBefore $remoteHead
if ($LASTEXITCODE -ne 0) {
    Fail-Sync "Local branch '$Branch' ($headBefore) cannot fast-forward to $remoteRef ($remoteHead); manual reconciliation required." 7
}

& git -C $resolved merge --ff-only $remoteRef
if ($LASTEXITCODE -ne 0) { Fail-Sync "Fast-forward merge failed for $remoteRef." 8 }

$result.head_after = (& git -C $resolved rev-parse HEAD).Trim()
$result.status = 'SYNCED'
$result.action = 'fast_forward'
$result | ConvertTo-Json -Depth 4
exit 0
