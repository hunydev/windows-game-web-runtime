$ErrorActionPreference = "Stop"

$Root = Resolve-Path (Join-Path $PSScriptRoot "..")

Push-Location $Root
try {
  node ".\web\serve.mjs"
} finally {
  Pop-Location
}
