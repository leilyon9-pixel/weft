# Launch a disposable copy so the release build can replace pinode.exe on Windows.
param([switch]$Build)
$ErrorActionPreference = 'Stop'
$release = Join-Path $PSScriptRoot 'target\release'
if ($Build -or !(Test-Path -LiteralPath (Join-Path $release 'pinode.exe'))) {
    & (Join-Path $PSScriptRoot 'build.ps1')
}
$preview = Join-Path $PSScriptRoot 'target\preview'
[System.IO.Directory]::CreateDirectory($preview) | Out-Null
foreach ($name in 'pinode.exe','pinode_live.dll') {
    Copy-Item -LiteralPath (Join-Path $release $name) -Destination (Join-Path $preview $name) -Force
}
Start-Process -FilePath (Join-Path $preview 'pinode.exe') -WorkingDirectory $PSScriptRoot -ArgumentList ('"' + $PSScriptRoot + '"')
