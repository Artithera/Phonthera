$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
cargo build --release
if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed.' }
Copy-Item '.\target\release\phonthera.exe' '.\Phonthera.exe' -Force
Write-Host 'Built Phonthera.exe. Open it from this directory.'
