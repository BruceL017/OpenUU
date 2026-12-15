# No production credentials: start two real helpers against an isolated local control server.
$ErrorActionPreference = "Stop"
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    cargo build --locked --release -p openuu-coord
    if ($LASTEXITCODE) { throw "Test coordinator build failed" }
    $env:OPENUU_TEST_COORD_BIN = (Resolve-Path "target\release\openuu-coord.exe").Path
    $artifacts = cargo test --locked --release -p openuu-core --lib --no-run --message-format=json-render-diagnostics
    if ($LASTEXITCODE) { throw "Core tests failed to compile" }
    $env:OPENUU_TEST_BINARY = $artifacts | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.executable -and $_.target.name -eq "openuu_core" } |
        Select-Object -First 1 -ExpandProperty executable
    if (!$env:OPENUU_TEST_BINARY) { throw "Missing test binary" }
    & $env:OPENUU_TEST_BINARY --test-threads=1 tailscale:: overlay_addresses_stay
    if ($LASTEXITCODE) { throw "Tailscale routing tests failed" }
    Set-Location crates\openuu-core\tsnet
    go test -mod=readonly -tags=ts_omit_logtail -count=1 -timeout=120s -v ./cmd/openuu-tailscale
    if ($LASTEXITCODE) { throw "Tailscale integration failed" }
} finally {
    Remove-Item Env:OPENUU_TEST_BINARY, Env:OPENUU_TEST_COORD_BIN -ErrorAction SilentlyContinue
    Pop-Location
}
