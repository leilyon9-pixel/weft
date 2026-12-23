param([switch]$Test)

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
    # A trigger server left running holds the program about to be replaced.
    $built = Join-Path $PSScriptRoot 'target\release\weft-cli.exe'
    if (Test-Path -LiteralPath $built) {
        try { & $built flow trigger stop *> $null } catch {}
    }
    if ($Test) {
        & $cargo @toolchain test --locked --release
    } else {
        & $cargo @toolchain build --locked --release
    }
    if ($LASTEXITCODE -ne 0) { throw 'Cargo did not complete successfully.' }
} finally {
    Pop-Location
}
