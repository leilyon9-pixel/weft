# Launch a disposable copy so the release build can replace pinode.exe on Windows.
param([switch]$Build)
$ErrorActionPreference = 'Stop'
$release = Join-Path $PSScriptRoot 'target\release'
if ($Build -or !(Test-Path -LiteralPath (Join-Path $release 'pinode.exe'))) {
    & (Join-Path $PSScriptRoot 'build.ps1')
}
$preview = Join-Path $PSScriptRoot 'target\preview'
[System.IO.Directory]::CreateDirectory($preview) | Out-Null
Copy-Item -LiteralPath (Join-Path $release 'pinode.exe') -Destination (Join-Path $preview 'pinode.exe') -Force
Copy-Item -LiteralPath (Join-Path $release 'pinode-cli.exe') -Destination (Join-Path $preview 'pinode-cli.exe') -Force
Start-Process -FilePath (Join-Path $preview 'pinode.exe') -WorkingDirectory $PSScriptRoot -ArgumentList ('"' + $PSScriptRoot + '"')
