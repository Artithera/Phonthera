# Release CI only. Never invoked by end-user setup.
param([Parameter(Mandatory)][ValidateSet('CUDA','Vulkan','CPU')][string]$Backend)
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
function Run([string]$Command,[string[]]$Arguments) {
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Command failed ($LASTEXITCODE)" }
}
$root = (Get-Location).Path
$kind = $Backend.ToLowerInvariant()
$source = Join-Path $root 'upstream/llama.cpp-omni'
New-Item -ItemType Directory -Force (Split-Path $source) | Out-Null
# Pin the engine revision so each backend is built from identical source.
$revision = '76819dd4b11132bc73cb0a5c0855571a6ea3999f'
Run 'git' @('init',$source)
Run 'git' @('-C',$source,'remote','add','origin','https://github.com/tc-mb/llama.cpp-omni.git')
Run 'git' @('-C',$source,'fetch','--depth','1','origin',$revision)
Run 'git' @('-C',$source,'checkout','--detach','FETCH_HEAD')

# Windows compatibility fixes for the pinned upstream revision.
function Replace-Required([string]$Path,[string]$Old,[string]$New) {
    $content = [IO.File]::ReadAllText($Path)
    if (-not $content.Contains($Old)) { throw "Upstream patch context missing: $Path" }
    [IO.File]::WriteAllText($Path,$content.Replace($Old,$New),[Text.UTF8Encoding]::new($false))
}
$mmap = Join-Path $source 'src/llama-mmap.h'
Replace-Required $mmap '#include <memory>' "#include <memory>`n#include <string>"
$moe = Join-Path $source 'src/llama-moe-slot.cpp'
Replace-Required $moe '#include <io.h>' "#include <io.h>`nstruct iovec { void * iov_base; size_t iov_len; };"
Replace-Required $moe 'const ssize_t result = _read(fd, cur[0].iov_base, (unsigned int) cur[0].iov_len);' 'const int result = _read(fd, cur[0].iov_base, (unsigned int) std::min(cur[0].iov_len, (size_t) INT_MAX));'
$build = Join-Path $source 'build-release'
$flags = @('-S',$source,'-B',$build,'-G','Visual Studio 17 2022','-A','x64','-DGGML_NATIVE=OFF','-DLLAMA_BUILD_TESTS=OFF','-DLLAMA_BUILD_EXAMPLES=OFF','-DLLAMA_BUILD_TOOLS=ON','-DLLAMA_CURL=OFF','-DBUILD_SHARED_LIBS=ON')
if ($Backend -eq 'CUDA') { $flags += @('-DGGML_CUDA=ON','-DCMAKE_CUDA_ARCHITECTURES=61-real;75-real;86-real;89-real;90-real;120-real;61-virtual') }
if ($Backend -eq 'Vulkan') { $flags += '-DGGML_VULKAN=ON' }
Run 'cmake' $flags
Run 'cmake' @('--build',$build,'--config','Release','--target','voxcpm2-cli','--parallel','4')
$exe = Get-ChildItem $build -Filter 'voxcpm2-cli.exe' -Recurse -File | Select-Object -First 1
if (-not $exe) { throw 'Backend executable not produced.' }
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist 'backend'
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe.FullName $stage
Get-ChildItem $build -Filter '*.dll' -Recurse -File | Where-Object { $_.FullName -notmatch 'CMakeFiles' } | Copy-Item -Destination $stage -Force
if ($Backend -eq 'CUDA') {
    if (-not $env:CUDA_PATH) { throw 'CI CUDA_PATH not set.' }
    $cudaBin = Join-Path $env:CUDA_PATH 'bin'
    foreach ($pattern in @('cudart64_12.dll','cublas64_12.dll','cublasLt64_12.dll')) {
        $dll = Get-ChildItem $cudaBin -Filter $pattern -File | Select-Object -First 1
        if (-not $dll) { throw "Missing CUDA redistributable: $pattern" }
        Copy-Item $dll.FullName $stage -Force
    }
    foreach ($pattern in @('nvrtc64_*.dll','nvrtc-builtins64_*.dll','nvJitLink_*.dll')) {
        Get-ChildItem $cudaBin -Filter $pattern -File | Copy-Item -Destination $stage -Force
    }
    Get-ChildItem $env:CUDA_PATH -File | Where-Object { $_.Name -match 'EULA|license' } | Copy-Item -Destination $stage -Force
    'CUDA Toolkit 12.9.1; redistributable runtime libraries only.' | Set-Content (Join-Path $stage 'cuda-version.txt')
}
# Bundle the redistributable MSVC CRT rather than requiring compiler installation.
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$vs = & $vswhere -latest -products '*' -version '[17.0,18.0)' -property installationPath
if ($vs) {
    $crt = Get-ChildItem (Join-Path $vs 'VC/Redist/MSVC') -Directory | Sort-Object { [version]$_.Name } -Descending | ForEach-Object { Join-Path $_.FullName 'x64/Microsoft.VC143.CRT' } | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($crt) { Get-ChildItem $crt -Filter '*.dll' -File | Copy-Item -Destination $stage -Force }
}
$kind | Set-Content (Join-Path $stage 'backend-kind.txt')
& git -C $source rev-parse HEAD | Set-Content (Join-Path $stage 'upstream-commit.txt')
if ($LASTEXITCODE -ne 0) { throw 'Could not record upstream revision.' }
Copy-Item (Join-Path $source 'LICENSE') (Join-Path $stage 'llama.cpp-omni-LICENSE.txt')
$zip = Join-Path $dist "Phonthera-backend-windows-x64-$kind.zip"
# 7-Zip avoids Compress-Archive's file size limitations.
Push-Location $stage
try { Run '7z' @('a','-tzip','-mx=3',$zip,'*') } finally { Pop-Location }
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant() | Set-Content "$zip.sha256"
$portable = Join-Path $dist 'portable'
New-Item -ItemType Directory -Force $portable | Out-Null
Copy-Item (Join-Path $root 'target/release/phonthera.exe') (Join-Path $portable 'Phonthera.exe')
Copy-Item (Join-Path $root 'setup.ps1'),(Join-Path $root 'README.md') $portable
Copy-Item $stage (Join-Path $portable 'backend') -Recurse
$zip = Join-Path $dist "Phonthera-windows-x64-$kind.zip"
Push-Location $portable
try { Run '7z' @('a','-tzip','-mx=3',$zip,'*') } finally { Pop-Location }
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant() | Set-Content "$zip.sha256"
