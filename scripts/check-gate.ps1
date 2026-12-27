<#
.SYNOPSIS
  Unified QA gate runner for GlassDB phases.
#>
[CmdletBinding()]
param(
    [switch]$IncludeWasm,
    [switch]$WasmRelease,
    [switch]$IncludeWeb,
    [switch]$IncludeE2E
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot

function Run-Step {
    param(
        [string]$Name,
        [scriptblock]$Action
    )
    Write-Host "`n==> [$Name]"
    $global:LASTEXITCODE = 0
    & $Action
    if ($LASTEXITCODE -ne 0) {
        Write-Error "GATE FAILED at step: $Name (exit code $LASTEXITCODE)"
        exit $LASTEXITCODE
    }
    Write-Host "PASS: $Name"
}

try {
    Run-Step "cargo fmt --check" { cargo fmt --check }
    Run-Step "cargo clippy --all-targets -- -D warnings" { cargo clippy --all-targets -- -D warnings }
    Run-Step "cargo test --workspace" { cargo test --workspace }

    if ($IncludeWasm -or $WasmRelease) {
        if ($WasmRelease) {
            Run-Step "wasm-pack build crates/wasm --target web --release" {
                wasm-pack build crates/wasm --target web --release
            }
        } else {
            Run-Step "wasm-pack build crates/wasm --target web" {
                wasm-pack build crates/wasm --target web
            }
        }
    }

    if ($IncludeWeb) {
        Push-Location (Join-Path $RepoRoot "web")
        try {
            Run-Step "web: npx tsc --noEmit" { npx tsc --noEmit }
            Run-Step "web: npm run build" { npm run build }
        } finally {
            Pop-Location
        }
    }

    if ($IncludeE2E) {
        Push-Location (Join-Path $RepoRoot "web")
        try {
            Run-Step "web: Playwright E2E" { npx playwright test }
        } finally {
            Pop-Location
        }
    }

    Write-Host "`nALL GATE CHECKS PASSED."
    exit 0
} finally {
    Pop-Location
}
