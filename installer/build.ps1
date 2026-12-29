param(
  [Parameter(Mandatory=$true)][string]$Payload,
  [string]$Compiler = "makensis.exe",
  [string]$Output = "PhotonSearch-Setup-x64.exe"
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Payload).Path
$out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
if ($out -eq $exe) {throw "Choose a separate output file."}
& $Compiler /V2 "/DPAYLOAD=$exe" "/DOUTPUT=$out" "$PSScriptRoot\PhotonSearch.nsi"
if ($LASTEXITCODE -ne 0) {throw "NSIS build failed"}
Get-FileHash -LiteralPath $out -Algorithm SHA256
