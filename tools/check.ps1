# Local CI for the engine workspace (milestone M0): formatting, lints, tests, no_std build.
#   powershell -File tools\check.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$failed = @()

function Step($name, [scriptblock]$cmd) {
    Write-Host "== $name" -ForegroundColor Cyan
    & $cmd
    if ($LASTEXITCODE) { $script:failed += $name; Write-Host "   FAILED" -ForegroundColor Red }
}

Step 'fmt'            { cargo fmt --all --check }
Step 'clippy'         { cargo clippy --workspace --all-targets -- -D warnings }
Step 'test'           { cargo test --workspace }
# The fabric core must build without std and alloc (spec 04 §4.3).
Step 'no_std build'   { cargo build -p se-fabric --no-default-features }

if ($failed.Count) { Write-Host "FAILED: $($failed -join ', ')" -ForegroundColor Red; exit 1 }
Write-Host "all checks passed" -ForegroundColor Green
