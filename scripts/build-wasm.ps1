$ErrorActionPreference = "Stop"

$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$Cargo = if ($env:CARGO) {
  $env:CARGO
} else {
  Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
}
$BuildHost = if ($env:RUNTIME_WASM_BUILD_HOST) {
  $env:RUNTIME_WASM_BUILD_HOST.ToLowerInvariant()
} else {
  "auto"
}

function Test-WslRustToolchain {
  if (-not (Get-Command "wsl.exe" -ErrorAction SilentlyContinue)) {
    return $false
  }
  $null = & wsl.exe -- bash -lc 'export PATH="$HOME/.cargo/bin:$PATH"; export RUSTUP_TOOLCHAIN=stable; command -v cargo >/dev/null 2>&1 && rustup target list --installed | grep -qx wasm32-unknown-unknown' 2>$null
  $exitCode = $LASTEXITCODE
  return $exitCode -eq 0
}

function Build-WasmWithWsl {
  $buildCommand = @'
set -e
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=stable
export CARGO_TARGET_DIR="$HOME/.cache/windows-game-web-runtime-target"
cargo build --release --target wasm32-unknown-unknown
'@
  & wsl.exe --cd $Root.Path -- bash -lc $buildCommand
  if ($LASTEXITCODE -ne 0) {
    throw "WSL WASM cargo build failed with exit code $LASTEXITCODE"
  }
  $artifact = (& wsl.exe -- bash -lc 'wslpath -w "$HOME/.cache/windows-game-web-runtime-target/wasm32-unknown-unknown/release/windows_game_web_runtime.wasm"').Trim()
  if (-not (Test-Path -LiteralPath $artifact)) {
    throw "WSL WASM artifact was not found: $artifact"
  }
  Copy-Item -LiteralPath $artifact -Destination "web\windows_game_web_runtime.wasm" -Force
}

function Build-WasmWithWindows {
  & $Cargo build --release --target wasm32-unknown-unknown
  if ($LASTEXITCODE -ne 0) {
    throw "Windows WASM cargo build failed with exit code $LASTEXITCODE"
  }
  Copy-Item `
    -LiteralPath "target\wasm32-unknown-unknown\release\windows_game_web_runtime.wasm" `
    -Destination "web\windows_game_web_runtime.wasm" `
    -Force
}

Push-Location $Root
try {
  $useWsl = $BuildHost -ne "windows" -and (Test-WslRustToolchain)
  if ($BuildHost -eq "linux" -and -not $useWsl) {
    throw "RUNTIME_WASM_BUILD_HOST=linux was requested, but the WSL Rust WASM toolchain is unavailable"
  }
  if ($useWsl) {
    Build-WasmWithWsl
    $resolvedBuildHost = "WSL Linux"
  } else {
    Build-WasmWithWindows
    $resolvedBuildHost = "Windows"
  }
  Get-Item "web\windows_game_web_runtime.wasm" |
    Select-Object @{ Name = "BuildHost"; Expression = { $resolvedBuildHost } }, FullName, LastWriteTime, Length
} finally {
  Pop-Location
}
