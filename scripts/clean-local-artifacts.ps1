param(
  [switch]$IncludeDebugExports
)

$ErrorActionPreference = "Stop"

$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
$Artifacts = Join-Path $Root "_local-artifacts"

New-Item -ItemType Directory -Force -Path $Artifacts | Out-Null

$GeneratedDocs = Join-Path $Artifacts "docs-generated"
New-Item -ItemType Directory -Force -Path $GeneratedDocs | Out-Null

Get-ChildItem -LiteralPath (Join-Path $Root "docs") -File |
  Where-Object { @(".log", ".json", ".png") -contains $_.Extension.ToLowerInvariant() } |
  Move-Item -Destination $GeneratedDocs -Force

Get-ChildItem -LiteralPath (Join-Path $Root "docs") -Directory -Filter "m*-*" |
  ForEach-Object {
    $Target = Join-Path $GeneratedDocs $_.Name
    if (Test-Path $Target) {
      Get-ChildItem -LiteralPath $_.FullName -Force |
        Move-Item -Destination $Target -Force
      Remove-Item -LiteralPath $_.FullName -Force -Recurse
    } else {
      Move-Item -LiteralPath $_.FullName -Destination $GeneratedDocs -Force
    }
  }

if ($IncludeDebugExports -and (Test-Path (Join-Path $Root "break"))) {
  $BreakArtifacts = Join-Path $Artifacts "break"
  New-Item -ItemType Directory -Force -Path $BreakArtifacts | Out-Null
  Get-ChildItem -LiteralPath (Join-Path $Root "break") -File |
    Move-Item -Destination $BreakArtifacts -Force
}

Write-Host "local artifacts moved to $Artifacts"
