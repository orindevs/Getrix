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
    cargo clippy --workspace --all-targets --locked -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw "clippy failed" }

    Step "cargo test --workspace --locked"
    cargo test --workspace --locked
    if ($LASTEXITCODE -ne 0) { throw "tests failed" }

    Step "cargo deny + audit (advisory/license gate, audit 2026-12-24)"
    # Required gate: missing tools fail unless explicitly opted out locally.
    if ($env:GETRIX_SKIP_SUPPLY_GATE -eq "1") {
        Write-Warning "supply gate skipped via GETRIX_SKIP_SUPPLY_GATE=1 (local only)"
    } else {
        if (-not (Get-Command cargo-deny -ErrorAction SilentlyContinue)) {
            throw "cargo-deny not installed - install: cargo install cargo-deny --locked"
        }
        if (-not (Get-Command cargo-audit -ErrorAction SilentlyContinue)) {
            throw "cargo-audit not installed - install: cargo install cargo-audit --locked"
        }
        cargo deny check
        if ($LASTEXITCODE -ne 0) { throw "cargo deny failed" }
        cargo deny --manifest-path app/src-tauri/Cargo.toml --config deny.toml check
        if ($LASTEXITCODE -ne 0) { throw "cargo deny (tauri) failed" }
        cargo audit
        if ($LASTEXITCODE -ne 0) { throw "cargo audit failed" }
        cargo audit --file app/src-tauri/Cargo.lock
        if ($LASTEXITCODE -ne 0) { throw "cargo audit (tauri) failed" }
    }

    Step "flavor consistency + worker tests"
    bash scripts/check-flavor
    if ($LASTEXITCODE -ne 0) { throw "check-flavor failed" }
    node worker-shortcut/test.mjs
    if ($LASTEXITCODE -ne 0) { throw "worker tests failed" }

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
