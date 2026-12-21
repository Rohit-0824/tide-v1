[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$fixture = Join-Path $root ('.tmp\native-replay-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $fixture | Out-Null
$tape = Join-Path $fixture 'tape.csv'
$manifest = Join-Path $fixture 'manifest.json'
$config = Join-Path $fixture 'tide-desktop.json'
$utf8 = [System.Text.UTF8Encoding]::new($false)

# Identical synthetic tape to replay_control_checks_provenance_cohorts_and_calendar.
$rows = @(
    'now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty',
    '100,90,100,101,5,5',
    '100,92,101,102,5,5',
    '600,590,102,103,5,5',
    '1500,1499,103,104,5,5'
)
[IO.File]::WriteAllText($tape, (($rows -join "`n") + "`n"), $utf8)
$sha = (Get-FileHash -LiteralPath $tape -Algorithm SHA256).Hash.ToLowerInvariant()
$registration = [ordered]@{
    path = $tape
    expected_sha256 = $sha
    stream_id = 'fixture'
    instrument = [ordered]@{
        instrument_id = 'TCS'
        source_class = 'Synthetic'
        tick_size_paise = 1
        lot_size_shares = 1
        lower_circuit_paise = $null
        upper_circuit_paise = $null
        valid_from_ms = 0
        valid_until_ms = $null
    }
    session = [ordered]@{
        calendar_version = 'synthetic-test-v1'
        open_ms = 100
        entry_cutoff_ms = 550
        close_ms = 1500
        verified_open_session = $true
    }
    max_gap_ms = 550
}
[IO.File]::WriteAllText($manifest, ($registration | ConvertTo-Json -Depth 5), $utf8)

# Set TIDE_DESKTOP_CONFIG to this fresh path before launching the current
# candidate. First launch creates its own paper-only config and journal.
[pscustomobject]@{
    fixture_path = $fixture
    manifest_path = $manifest
    desktop_config_path = $config
    tape_sha256 = $sha
    expected_steps = @(
        @{ frames_applied = 2; session_status = 'Open'; gaps = 0; last_receive_ms = 100 },
        @{ frames_applied = 3; session_status = 'ExitOnly'; gaps = 0; last_receive_ms = 600 },
        @{ frames_applied = 4; session_status = 'Closed'; gaps = 1; last_receive_ms = 1500 },
        @{ frames_applied = 4; state = 'Finished'; gaps = 1; last_receive_ms = 1500 }
    )
} | ConvertTo-Json -Depth 5
