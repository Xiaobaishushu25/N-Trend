# Run from the worktree root after the locked Cargo tests have built the dependencies.
param([Parameter(Mandatory=$true)][string]$ResearchRoot)
$ErrorActionPreference = 'Stop'
python scripts/verify_zone_sources.py $ResearchRoot
if ($LASTEXITCODE) { throw 'Reference mismatch' }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$deps = Join-Path $target 'debug/deps'
$probe = Join-Path $target 'zone_probe.exe'
$links = @()
foreach ($lib in 'serde','serde_json') {
    $rlib = Get-ChildItem "$deps/lib$lib-*.rlib" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (!$rlib) { throw "Missing $lib in $deps" }
    $links += '--extern'
    $links += "$lib=$($rlib.FullName)"
}
rustc --edition 2021 -O scripts/zone_probe.rs -L "dependency=$deps" @links -o $probe
if ($LASTEXITCODE) { throw 'Probe compilation failed' }
node --max-old-space-size=384 scripts/verify_zone_port.cjs $ResearchRoot $probe
if ($LASTEXITCODE) { throw 'Q1 parity failed' }
