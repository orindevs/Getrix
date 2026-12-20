# Full local gate, Windows mirror of scripts/check (docs/12).
# Run from the repo root:  pwsh -File scripts/check.ps1
# Requires: Rust (stable, clippy, rustfmt), Node 22.
$ErrorActionPreference = "Stop"

function Step([string]$Name) { Write-Host "== $Name" }

Push-Location (Join-Path $PSScriptRoot "..")
try {
    Step "cargo fmt"
    cargo fmt --all --check
    if ($LASTEXITCODE -ne 0) { throw "fmt failed" }

    Step "cargo clippy (warnings denied)"
    cargo clippy --workspace --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw "clippy failed" }

    Step "cargo test --workspace"
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { throw "tests failed" }

    Step "cargo deny + audit (when installed, docs/12 rule 2)"
    if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
        cargo deny check
        if ($LASTEXITCODE -ne 0) { throw "cargo deny failed" }
    } else {
        Write-Host "cargo-deny not installed — skipping (install: cargo install cargo-deny)"
    }
    if (Get-Command cargo-audit -ErrorAction SilentlyContinue) {
        cargo audit
        if ($LASTEXITCODE -ne 0) { throw "cargo audit failed" }
    } else {
        Write-Host "cargo-audit not installed — skipping (install: cargo install cargo-audit)"
    }

    Step "extensions: typecheck + unit tests"
    if (-not (Test-Path "extensions\node_modules")) {
        throw "extensions/node_modules missing — run: cd extensions; npm install"
    }
    Push-Location extensions
    try {
        npx tsc --noEmit
        if ($LASTEXITCODE -ne 0) { throw "extensions tsc failed" }
        npm test
        if ($LASTEXITCODE -ne 0) { throw "extensions tests failed" }
    } finally { Pop-Location }

    Step "app/ui: typecheck"
    if (-not (Test-Path "app\ui\node_modules")) {
        throw "app/ui/node_modules missing — run: cd app/ui; npm install"
    }
    Push-Location app\ui
    try {
        npm run typecheck
        if ($LASTEXITCODE -ne 0) { throw "ui typecheck failed" }
    } finally { Pop-Location }

    Write-Host "check: all green"
} finally {
    Pop-Location
}
