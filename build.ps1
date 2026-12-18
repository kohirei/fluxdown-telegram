$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
$originalCargoHome = $env:CARGO_HOME
$originalRustupHome = $env:RUSTUP_HOME
try {
    $cargo = 'cargo.exe'
    if (!(Get-Command $cargo -ErrorAction SilentlyContinue) -and (Test-Path '.build/cargo/bin/cargo.exe')) {
        $cargo = Join-Path $PSScriptRoot '.build/cargo/bin/cargo.exe'
        $env:CARGO_HOME = Join-Path $PSScriptRoot '.build/cargo'
        $env:RUSTUP_HOME = Join-Path $PSScriptRoot '.build/rustup'
    }
    $target = Join-Path $PSScriptRoot 'native/target'
    & $cargo test --locked --release --manifest-path native/Cargo.toml --target-dir $target
    if ($LASTEXITCODE) { throw 'Rust tests failed.' }
    & $cargo build --locked --release --manifest-path native/Cargo.toml --target-dir $target
    if ($LASTEXITCODE) { throw 'Rust build failed.' }
    New-Item -ItemType Directory -Force bin | Out-Null
    Copy-Item "$target/release/telegram-core.exe" bin/telegram-core.exe -Force
    npx.cmd --yes fluxdown-plugin-sdk pack
    if ($LASTEXITCODE) { throw 'Plugin packaging failed.' }
    $manifest = Get-Content manifest.json -Raw | ConvertFrom-Json
    $name = ($manifest.identity -split '@', 2)[-1]
    $source = "$($manifest.identity)-$($manifest.version).fxplug"
    $target = "$name-$($manifest.version).fxplug"
    if ($source -ne $target -and (Test-Path $source)) { Move-Item $source $target -Force }
    npx.cmd --yes fluxdown-plugin-sdk validate
    if ($LASTEXITCODE) { throw 'Plugin validation failed.' }
} finally {
    $env:CARGO_HOME = $originalCargoHome
    $env:RUSTUP_HOME = $originalRustupHome
    Pop-Location
}
