param(
    [ValidateSet('Auto','CUDA','Vulkan','CPU')][string]$Backend = 'Auto',
    [string]$Repository,
    [string]$ReleaseTag = 'latest',
    [string]$BackendZip,
    [switch]$SkipModels,
    [switch]$SkipBackend
)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
function Download([string]$Url, [string]$Path, [switch]$Resume) {
    $curlArgs = @('-q','--fail','--location','--retry','3','--proto','=https','--proto-redir','=https')
    if ($Resume) { $curlArgs += @('--continue-at','-') }
    & curl.exe @curlArgs --output $Path $Url
    if ($LASTEXITCODE -ne 0) { throw "Download failed: $Url" }
}
if (-not (Get-Command curl.exe -ErrorAction SilentlyContinue)) { throw 'curl.exe (included with Windows 11) is required.' }
$dest = Join-Path $PSScriptRoot 'backend'
if (-not $SkipBackend) {
    if ($Backend -eq 'Auto') {
        $Backend = 'CPU'
        if (Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue) {
            $gpu = & nvidia-smi.exe --query-gpu=compute_cap --format=csv,noheader,nounits 2>$null
            if ($LASTEXITCODE -eq 0 -and @($gpu | Where-Object { $_ -match '^\s*(6\.1|7\.[05]|8\.[069]|9\.0|12\.0)\s*$' }).Count -gt 0) { $Backend = 'CUDA' }
        }
    }
    $kind = $Backend.ToLowerInvariant()
    $metadata = Join-Path $dest 'backend-kind.txt'
    $installed = (Test-Path (Join-Path $dest 'voxcpm2-cli.exe')) -and (Test-Path $metadata) -and ((Get-Content $metadata -Raw).Trim() -eq $kind)
    if ($installed -and -not $BackendZip) { Write-Host "Using installed $Backend backend." }
    else {
        $temp = Join-Path ([IO.Path]::GetTempPath()) ('phonthera-' + [guid]::NewGuid())
        New-Item -ItemType Directory $temp | Out-Null
        try {
            if ($BackendZip) { $zip = (Resolve-Path $BackendZip).Path }
            else {
                if (-not $Repository -and (Get-Command git -ErrorAction SilentlyContinue)) {
                    $remote = & git remote get-url origin 2>$null
                    if ($LASTEXITCODE -eq 0 -and $remote -match '^(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)([\w.-]+/[\w.-]+?)(?:\.git)?/?$') { $Repository = $Matches[1] }
                }
                if ($Repository -notmatch '^[\w.-]+/[\w.-]+$') { throw 'No GitHub repository found. Use -Repository OWNER/REPO or -BackendZip PATH after building a release on GitHub Actions.' }
                $asset = "Phonthera-backend-windows-x64-$kind.zip"
                if ($ReleaseTag -eq 'latest') { $url = "https://github.com/$Repository/releases/latest/download/$asset" }
                else {
                    if ($ReleaseTag -notmatch '^[\w.-]+$') { throw 'Invalid release tag.' }
                    $url = "https://github.com/$Repository/releases/download/$ReleaseTag/$asset"
                }
                $zip = Join-Path $temp $asset
                Write-Host "Downloading $Backend backend from $Repository ($ReleaseTag)..."
                Download $url $zip
                Download "$url.sha256" "$zip.sha256"
                $expected = ((Get-Content "$zip.sha256" -Raw).Trim() -split '\s+')[0]
                if ($expected -notmatch '^[a-fA-F0-9]{64}$' -or (Get-FileHash $zip -Algorithm SHA256).Hash -ne $expected) { throw 'Backend SHA-256 verification failed.' }
            }
            $stage = Join-Path $temp 'backend'
            Expand-Archive -LiteralPath $zip -DestinationPath $stage
            if (-not (Test-Path (Join-Path $stage 'voxcpm2-cli.exe')) -or -not (Test-Path (Join-Path $stage 'backend-kind.txt')) -or (Get-Content (Join-Path $stage 'backend-kind.txt') -Raw).Trim() -ne $kind) { throw "Archive does not contain the requested $Backend Phonthera backend." }
            # Replace only the runtime directory; keep existing models and settings.
            $backup = "$dest.old-$([guid]::NewGuid())"
            if (Test-Path $dest) { Move-Item $dest $backup }
            try { Move-Item $stage $dest }
            catch { if (Test-Path $backup) { Move-Item $backup $dest }; throw }
            if (Test-Path $backup) { Remove-Item $backup -Recurse -Force }
        } finally { Remove-Item $temp -Recurse -Force -ErrorAction SilentlyContinue }
    }
}
if (-not $SkipModels) {
    $modelDir = Join-Path $PSScriptRoot 'models'
    New-Item -ItemType Directory -Force $modelDir | Out-Null
    $repo = 'https://huggingface.co/DennisHuang648/VoxCPM2-GGUF/resolve/f0471be7aaad1399cac7978909fcc40d96e017d3'
    foreach ($name in @('VoxCPM2-BaseLM-Q8_0.gguf','VoxCPM2-Acoustic-F16.gguf')) {
        $file = Join-Path $modelDir $name
        if (Test-Path $file) { Write-Host "Already downloaded: $name"; continue }
        Download "$repo/$name" "$file.part" -Resume
        Move-Item "$file.part" $file
    }
}
Write-Host 'Setup complete. Launch Phonthera.exe.'
