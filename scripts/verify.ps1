$ErrorActionPreference = "Stop"

$Root = Resolve-Path (Join-Path $PSScriptRoot "..")

Push-Location $Root
try {
  cargo fmt --check
  if ($LASTEXITCODE -ne 0) { throw "cargo fmt failed" }
  cargo test --all-targets
  if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }

  Push-Location (Join-Path $Root "web")
  try {
    npm run verify:boundary
    if ($LASTEXITCODE -ne 0) { throw "copyright boundary audit failed" }
  } finally {
    Pop-Location
  }
} finally {
  Pop-Location
}
