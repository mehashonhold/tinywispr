# Builds the installer: target\release\bundle\nsis\TinyWispr_<version>_x64-setup.exe
# Needs Rust and NSIS 3 (makensis on the PATH, in $env:MAKENSIS, or the copy Tauri downloaded).
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root

$makensis = @(
    $env:MAKENSIS,
    (Get-Command makensis -ErrorAction SilentlyContinue).Source,
    "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe",
    "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $makensis) { throw 'makensis was not found. Install NSIS 3 or set $env:MAKENSIS.' }

if (-not (Test-Path app\resources\models\en-ru-uk.tzf.gz)) {
    cargo run -p tinywispr-core --example fetch_included
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}
# Panic messages contain source paths, which would put this PC's user name into the program.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$root=tinywispr" -join [char]0x1f
cargo build --release -p tinywispr -p tinywispr-cli
if ($LASTEXITCODE) { exit $LASTEXITCODE }

$version = ((cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages |
    Where-Object name -eq 'tinywispr').version
$out = "$root\target\release\bundle\nsis"
New-Item -ItemType Directory -Force $out | Out-Null
& $makensis /V2 "/DVERSION=$version" "/DROOT=$root" "/DOUTFILE=$out\TinyWispr_${version}_x64-setup.exe" app\installer.nsi
exit $LASTEXITCODE
