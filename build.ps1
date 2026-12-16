param([switch]$Test, [switch]$Runtime, [switch]$Watch)

$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    $localGcc = Join-Path $env:LOCALAPPDATA 'PiNode\gcc\mingw64\bin'
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    $toolchain = @()
    if (Test-Path -LiteralPath (Join-Path $localGcc 'gcc.exe')) {
        $env:Path = "$localGcc;$cargoBin;$env:Path"
        $toolchain = @('+stable-x86_64-pc-windows-gnu')
    }
    $cargo = (Get-Command cargo.exe -ErrorAction SilentlyContinue).Source
    if (!$cargo) { $cargo = Join-Path $cargoBin 'cargo.exe' }
    function Publish-Runtime {
        $output = ( & $cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json ).target_directory
        $release = Join-Path $output 'release'
        $source = Join-Path $release 'pinode_runtime.dll'
        $live = Join-Path $release 'pinode_live.dll'
        $stage = Join-Path $release ([guid]::NewGuid().ToString() + '.tmp')
        try {
            [IO.File]::Copy($source, $stage)
            if ([IO.File]::Exists($live)) {
                [IO.File]::Replace($stage, $live, [NullString]::Value)
            } else {
                [IO.File]::Move($stage, $live)
            }
        } finally {
            if ([IO.File]::Exists($stage)) { [IO.File]::Delete($stage) }
        }
    }
    if ($Watch) {
        $signature = $null
        while ($true) {
            $current = (Get-ChildItem "$PSScriptRoot/runtime" -Recurse -File | ForEach-Object { "$($_.FullName):$($_.LastWriteTimeUtc.Ticks):$($_.Length)" }) -join "|"
            if ($signature -ne $current) {
                & $cargo @toolchain build --locked --release -p pinode-runtime
                if ($LASTEXITCODE -eq 0) { Publish-Runtime }
                $signature = $current
            }
            Start-Sleep -Milliseconds 400
        }
    } elseif ($Runtime) {
        & $cargo @toolchain build --locked --release -p pinode-runtime
    } elseif ($Test) {
        & $cargo @toolchain test --locked --release
    } else {
        & $cargo @toolchain build --locked --release
    }
    if ($LASTEXITCODE -ne 0) { throw 'Cargo did not complete successfully.' }
    if (!$Test) { Publish-Runtime }
} finally {
    Pop-Location
}
