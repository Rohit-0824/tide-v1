$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath (Join-Path $PSScriptRoot 'lab')
try {
    cargo test --locked --offline -j 1
    if ($LASTEXITCODE -ne 0) { throw 'Lab tests failed' }
    $inputRows = Get-Content -LiteralPath 'fixtures/rounds.csv'
    $control = $inputRows | cargo run -q --locked --offline
    if ($LASTEXITCODE -ne 0 -or $control[-1] -ne 'state=FLAT entries=0 closed_net_p=0 locked=false') { throw 'Certainty mode failed' }
    $expectedRows = Get-Content -LiteralPath 'fixtures/expected.txt'
    foreach ($attempt in 1..3) {
        $observed = $inputRows | cargo run -q --locked --offline -- --paper 1
        if ($LASTEXITCODE -ne 0 -or (($observed -join "\n") -cne ($expectedRows -join "\n"))) { throw "Replay mismatch on run $attempt" }
    }
    Write-Output 'PASS: default abstention, 3 identical paper traces, -2533 paise closed net.'
} finally {
    Pop-Location
}
