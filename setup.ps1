param(
    [ValidateSet('Auto','CUDA','Vulkan','CPU')][string]$Backend = 'Auto',
    [switch]$SkipModels,
    [switch]$SkipBackend
)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$root = $PSScriptRoot
$cache = Join-Path $root 'downloads'
New-Item -ItemType Directory -Force $cache | Out-Null
function Get-Verified([string]$Url,[string]$Path,[string]$Sha) {
    if ((Test-Path -LiteralPath $Path) -and (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Sha) { return }
    $part = "$Path.part"
    # A completed partial file may have survived an interrupted verification.
    if (-not (Test-Path -LiteralPath $part) -or (Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash -ne $Sha) {
        Write-Host "Downloading $(Split-Path -Leaf $Path)"
        & curl.exe -q --fail --location --retry 3 --proto '=https' --proto-redir '=https' --continue-at - --output $part $Url
        if ($LASTEXITCODE -ne 0) { throw "Download failed: $Url (partial file retained; retry setup)" }
    }
    if ((Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash -ne $Sha) { Remove-Item -LiteralPath $part -Force; throw "SHA-256 mismatch: $Url" }
    Move-Item -LiteralPath $part -Destination $Path -Force
}
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue)) { throw 'Windows curl.exe is required.' }
if ($Backend -eq 'Auto') {
    $Backend = 'CPU'
    if (Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue) {
        $gpu = & nvidia-smi.exe --query-gpu=compute_cap --format=csv,noheader,nounits 2>$null
        if ($LASTEXITCODE -eq 0 -and @($gpu | Where-Object { $_ -match '^\s*(6\.1|7\.[05]|8\.[069]|9\.0|12\.0)\s*$' }).Count -gt 0) { $Backend = 'CUDA' }
    }
    if ($Backend -eq 'CPU') {
        $adapters = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue
        if (@($adapters | Where-Object { $_.Name -match 'AMD|Radeon|Intel|NVIDIA' }).Count -gt 0) { $Backend = 'Vulkan' }
    }
}
$kind = $Backend.ToLowerInvariant()
$release = 'https://github.com/alexturkey/voxcpm2-turkce-ses-tasarimi/releases/download/v0.3.2'
$prefix = 'voxcpm2-turkce-ses-tasarimi-motor-v0.3.2-win64-'
$runtime = @('cudart64_12.dll','cublas64_12.dll','cublasLt64_12.dll','cufft64_11.dll')
if ($Backend -eq 'CUDA') {
    $asset = $prefix + 'cuda12.8.zip'
    $sha = '46b554ba8b734c3ab477186671f242d323956a47e184858a6b2899788979f6a9'
    $exeSha = 'c3e05aedcd3b6d027ac0b61c65688e1ef7099fcce7af96f2c8aa1fc18ae8ef3d'
} else {
    # The compatible Vulkan build includes the CPU backend and supports all x64 processors.
    $asset = $prefix + 'vulkan-uyumlu.zip'
    $sha = 'dcebb7ab950f4f8905cd2241d81dc488d9d77ac2b659e688a1ee8d3c50ffd333'
    $exeSha = '8ad5957384f7774333c095673d05a1c98d5540a7dda37705ce5898c2578721b2'
}
$dest = Join-Path $root 'backend'
if (-not $SkipBackend) {
    $exe = Join-Path $dest 'audiocpp_cli.exe'
    $marker = Join-Path $dest 'backend-kind.txt'
    $installed = (Test-Path -LiteralPath $exe) -and (Test-Path -LiteralPath $marker) -and ((Get-Content -LiteralPath $marker -Raw).Trim() -eq $kind) -and ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -eq $exeSha)
    if ($installed -and $Backend -eq 'CUDA') { foreach ($dll in $runtime) { if (-not (Test-Path (Join-Path $dest $dll))) { $installed = $false } } }
    if (-not $installed) {
        $temp = Join-Path $root ('.backend-stage-' + [guid]::NewGuid())
        $stage = Join-Path $temp 'bin'
        New-Item -ItemType Directory -Force $stage | Out-Null
        try {
            $archive = Join-Path $cache $asset
            Get-Verified "$release/$asset" $archive $sha
            Expand-Archive -LiteralPath $archive -DestinationPath (Join-Path $temp 'engine') -Force
            $engines = @(Get-ChildItem (Join-Path $temp 'engine') -Recurse -File -Filter 'audiocpp_cli.exe')
            if ($engines.Count -ne 1 -or (Get-FileHash -LiteralPath $engines[0].FullName -Algorithm SHA256).Hash -ne $exeSha) { throw 'Engine executable verification failed.' }
            Get-ChildItem $engines[0].DirectoryName | Copy-Item -Destination $stage -Recurse -Force
            if ($Backend -eq 'CUDA') {
                $packages = @(
                    @{ component='cuda_cudart'; file='cuda_cudart-windows-x86_64-12.8.90-archive.zip'; sha='4a39058fd8519444a81cfc7ae055d136f48d1a31ffa41ae255b35b2edd61e13b' },
                    @{ component='libcublas'; file='libcublas-windows-x86_64-12.8.5.5-archive.zip'; sha='0a2beedd7c1203cb9de5e5ab11943d27e41ee5d18dc3810b21bcd75be7e57a05' },
                    @{ component='libcufft'; file='libcufft-windows-x86_64-11.3.3.83-archive.zip'; sha='cc6e0ba958cf23387b462017a24464c72bd901549046133f3d1ebcc3d7444c90' }
                )
                foreach ($p in $packages) {
                    $archive = Join-Path $cache $p.file
                    Get-Verified "https://developer.download.nvidia.com/compute/cuda/redist/$($p.component)/windows-x86_64/$($p.file)" $archive $p.sha
                    $unpack = Join-Path $temp $p.component
                    Expand-Archive -LiteralPath $archive -DestinationPath $unpack -Force
                    Get-ChildItem $unpack -Recurse -File -Filter '*.dll' | Copy-Item -Destination $stage -Force
                    $licenses = @(Get-ChildItem $unpack -Recurse -File | Where-Object { $_.Name -match 'license|eula' })
                    foreach ($license in $licenses) { Copy-Item $license.FullName (Join-Path $stage ($p.component + '-' + $license.Name)) -Force }
                    Remove-Item $unpack -Recurse -Force
                }
                foreach ($dll in $runtime) { if (-not (Test-Path (Join-Path $stage $dll))) { throw "Missing runtime DLL: $dll" } }
            }
            $kind | Set-Content (Join-Path $stage 'backend-kind.txt')
            $backup = "$dest.old-$([guid]::NewGuid())"
            if (Test-Path $dest) { Move-Item $dest $backup }
            try { Move-Item $stage $dest } catch { if (Test-Path $backup) { Move-Item $backup $dest }; throw }
            if (Test-Path $backup) { Remove-Item $backup -Recurse -Force }
        } finally { Remove-Item $temp -Recurse -Force -ErrorAction SilentlyContinue }
    }
    Write-Host "Precompiled $Backend backend ready."
}
if (-not $SkipModels) {
    $modelDir = Join-Path $root 'models'
    New-Item -ItemType Directory -Force $modelDir | Out-Null
    $model = Join-Path $modelDir 'voxcpm2-q8_0.gguf'
    Get-Verified 'https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/661a224e9d9adbd49c01626f85e426f5f425d771/VoxCPM2-GGUF/voxcpm2-q8_0.gguf' $model 'c8e01ab4416011e12a28f24ede298a1aa5ce64b43f8e8aaad53b1e2fe7c96432'
    if ((Get-Item $model).Length -ne 2955000480) { throw 'Unexpected model size.' }
}
Write-Host 'Setup complete. Launch Phonthera.exe.'
