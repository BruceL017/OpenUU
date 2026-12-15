# Build a separate, optional helper. Only its SHA-256 is compiled into OpenUU.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root "build\plugins"
New-Item -ItemType Directory -Force -Path $out | Out-Null
$oldCgo = $env:CGO_ENABLED
$oldEncoding = $env:PYTHONUTF8
Push-Location (Join-Path $root "crates\openuu-core\tsnet")
try {
    $env:CGO_ENABLED = "0"
    $env:PYTHONUTF8 = "1"
    go build -mod=readonly -tags=ts_omit_logtail -trimpath -ldflags="-s -w" -o "$out\OpenUU-Tailscale-win-x64.exe" ./cmd/openuu-tailscale
    if ($LASTEXITCODE -ne 0) { throw "Windows Tailscale plugin build failed" }
    python "$PSScriptRoot\tailscale-notices.py" | Set-Content -Encoding utf8 "$out\OpenUU-Tailscale-win-x64-notices.txt"
    if ($LASTEXITCODE -ne 0) { throw "Tailscale license collection failed" }
} finally {
    $env:CGO_ENABLED = $oldCgo
    $env:PYTHONUTF8 = $oldEncoding
    Pop-Location
}
