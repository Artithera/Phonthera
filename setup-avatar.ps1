param(
    [ValidateSet('CUDA','Vulkan','CPU')][string]$Backend = 'Vulkan',
    [ValidateSet('full','realtime')][string]$Quality = 'full'
)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$root = Join-Path $PSScriptRoot 'avatar-runtime'
$cache = Join-Path $root 'downloads'
New-Item -ItemType Directory -Force $cache | Out-Null
function VerifiedDownload([string]$Url,[string]$Path,[string]$Sha) {
    if ($Sha -notmatch '^[a-fA-F0-9]{64}$') { throw 'Missing or malformed publisher SHA-256.' }
    if ((Test-Path -LiteralPath $Path) -and (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Sha) { return }
    $part = "$Path.part"
    & curl.exe -q --fail --location --retry 3 --proto '=https' --proto-redir '=https' --output $part $Url
    if ($LASTEXITCODE -ne 0) { throw "Download failed: $Url" }
    if ((Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash -ne $Sha) { Remove-Item -LiteralPath $part -Force; throw "SHA-256 mismatch: $Url" }
    Move-Item -LiteralPath $part -Destination $Path -Force
}
function InstallZip([string]$Name,[string]$Url,[string]$Sha,[string]$Destination,[string]$Exe,[string]$ExtraUrl='', [string]$ExtraSha='') {
    $marker = Join-Path $Destination '.verified'
    if ((Test-Path (Join-Path $Destination $Exe)) -and (Test-Path $marker) -and ((Get-Content $marker -Raw).Trim() -eq "$Sha $ExtraSha".Trim())) { return }
    $stage = Join-Path $root ('.stage-' + [guid]::NewGuid())
    New-Item -ItemType Directory -Force $stage | Out-Null
    try {
        $zip = Join-Path $cache "$Name.zip"
        VerifiedDownload $Url $zip $Sha
        Expand-Archive -LiteralPath $zip -DestinationPath (Join-Path $stage 'package') -Force
        $bins = @(Get-ChildItem (Join-Path $stage 'package') -Recurse -File -Filter $Exe)
        if ($bins.Count -ne 1) { throw "Expected one $Exe in $Name archive." }
        $bin = Join-Path $stage 'bin'
        New-Item -ItemType Directory -Force $bin | Out-Null
        Get-ChildItem -LiteralPath $bins[0].DirectoryName -Force | Copy-Item -Destination $bin -Recurse -Force
        # Retain upstream licensing files alongside the downloaded binaries.
        $notices = Join-Path $bin 'notices'
        New-Item -ItemType Directory -Force $notices | Out-Null
        $n = 0
        Get-ChildItem (Join-Path $stage 'package') -Recurse -File | Where-Object { $_.Name -match '^(LICENSE|NOTICE|COPYING|COPYRIGHT)' } | ForEach-Object {
            $n++; Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $notices "$n-$($_.Name)")
        }
        if ($ExtraUrl) {
            $extra = Join-Path $cache "$Name-runtime.zip"
            VerifiedDownload $ExtraUrl $extra $ExtraSha
            Expand-Archive -LiteralPath $extra -DestinationPath (Join-Path $stage 'runtime') -Force
            Get-ChildItem (Join-Path $stage 'runtime') -Recurse -File -Filter '*.dll' | Copy-Item -Destination $bin -Force
        }
        "$Sha $ExtraSha".Trim() | Set-Content (Join-Path $bin '.verified')
        $backup = "$Destination.old-$([guid]::NewGuid())"
        if (Test-Path $Destination) { Move-Item -LiteralPath $Destination -Destination $backup }
        try { Move-Item -LiteralPath $bin -Destination $Destination } catch {
            if (Test-Path $backup) { Move-Item -LiteralPath $backup -Destination $Destination }
            throw
        }
        if (Test-Path $backup) { Remove-Item -LiteralPath $backup -Recurse -Force }
    } finally { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
}
$release = 'https://github.com/0xShug0/audio.cpp/releases/download/v0.9.7'
$engine = Join-Path $root $Backend.ToLowerInvariant()
switch ($Backend) {
    'CUDA' {
        InstallZip 'audio-cuda12.4-v0.9.7' "$release/audio-v0.9.7-bin-windows-x64-cuda12.4.zip" '441597172ea58ce1ff8d0b78e30e65dbc71897cb8d2abd6df0bc717e64120cce' $engine 'audiocpp_cli.exe' "$release/audio-v0.9.7-cudart-windows-x64-cuda12.4.zip" '4a4118d416c211671709c2237cd0ea3b8be4783f02ad894dff8571fabf4cc99a'
    }
    'Vulkan' {
        InstallZip 'audio-vulkan-portable-v0.9.7' "$release/audio-v0.9.7-bin-windows-x64-vulkan-portable.zip" '8adbafdc9156f6ed5b5e2d15c9e4ece773f5b21a532ff3e28f106b5e5222ae36' $engine 'audiocpp_cli.exe'
    }
    'CPU' {
        InstallZip 'audio-cpu-portable-v0.9.7' "$release/audio-v0.9.7-bin-windows-x64-cpu-portable.zip" 'd6eb194ad9e009d962ac0274825bb042e12d9db82976ca992d6c27cbc6bd078f' $engine 'audiocpp_cli.exe'
    }
}
InstallZip 'ffmpeg-9.1' 'https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-full_build.zip' 'F9A83BE8F97B8989A223A15E4AF234ACCD0842BACF7C126AF5A3AAE759785E48' (Join-Path $root 'ffmpeg') 'ffmpeg.exe'
$modelDir = Join-Path $root 'models'
New-Item -ItemType Directory -Force $modelDir | Out-Null
$name = "talkinghead-$Quality-f32.gguf"
$model = Join-Path $modelDir $name
$lockPath = "$model.lock.json"
if (Test-Path -LiteralPath $lockPath) {
    $lock = Get-Content -LiteralPath $lockPath -Raw | ConvertFrom-Json
} else {
    # Resolve once using the publisher's Git LFS metadata, then persist the exact commit and digest.
    $repo = 'https://huggingface.co/api/models/audio-cpp/TalkingHead-GGUF'
    $info = Invoke-RestMethod "$repo/revision/main"
    $revision = [string]$info.sha
    if ($revision -notmatch '^[a-f0-9]{40}$') { throw 'Invalid model revision.' }
    $entries = @(Invoke-RestMethod "$repo/tree/$revision")
    $entry = @($entries | Where-Object { $_.path -eq $name -and $_.type -eq 'file' })
    if ($entry.Count -ne 1 -or $entry[0].lfs.oid -notmatch '^[a-f0-9]{64}$') { throw 'Model LFS SHA-256 not available.' }
    $lock = @{ revision=$revision; sha256=[string]$entry[0].lfs.oid }
    $lock | ConvertTo-Json | Set-Content -LiteralPath $lockPath -Encoding UTF8
}
if ([string]$lock.revision -notmatch '^[a-f0-9]{40}$') { throw 'Invalid stored model revision.' }
VerifiedDownload "https://huggingface.co/audio-cpp/TalkingHead-GGUF/resolve/$($lock.revision)/$name" $model $lock.sha256
# Check executable loading now rather than discover missing DLLs during a render.
& (Join-Path $root 'ffmpeg\ffmpeg.exe') -version | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'FFmpeg failed to start.' }
if (-not (Test-Path (Join-Path $root 'ffmpeg\ffprobe.exe')) -or -not (Test-Path (Join-Path $root 'ffmpeg\ffplay.exe'))) { throw 'FFmpeg tools missing.' }
& (Join-Path $engine 'audiocpp_cli.exe') --help | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Avatar engine failed to start; try the portable Vulkan or CPU build.' }
Write-Host "Avatar runtime ready ($Backend, $Quality)."
