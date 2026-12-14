# Phonthera

Local VoxCPM2 voice design and cloning in a dark Rust desktop application. No Python, CUDA Toolkit, CMake, or API key required.

## Windows

Download Phonthera-windows-x64.zip from Releases, extract it, and launch Phonthera.exe. Click **Download engine and models**. On first setup, Phonthera downloads the pinned audio.cpp-based v0.3.2 engine, its runtime libraries if needed, and a single compatible VoxCPM2 Q8_0 GGUF (2.96 GB). The CUDA engine archive is 129 MB; separate NVIDIA CUDA 12.8 runtime downloads are approximately 720 MB. Downloads are verified against pinned SHA-256 digests and cached. Subsequent use is local and offline.

From an existing source checkout (Git Bash/UCRT64):

```bash
git pull origin main
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ./setup.ps1 -Backend CUDA &&
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ./build.ps1 &&
./Phonthera.exe
```

Only the optional local Rust build requires a compiler. You can instead download the Phonthera-windows-x64 artifact from a successful Windows build in GitHub Actions and extract it into the project directory. Setup accepts -Backend Auto, CUDA, Vulkan, or CPU; -SkipModels and -SkipBackend are also available. Auto recognizes supported NVIDIA GPUs (including Pascal SM 6.1); otherwise it chooses Vulkan on a recognized display adapter, or CPU. Vulkan/CPU use the compatible x64 Vulkan package. The upstream CUDA package was tested on a GTX 1050 Ti; Phonthera itself still requires an end-to-end GPU test. A compatible NVIDIA driver or Vulkan driver is required; some systems may require the Microsoft Visual C++ redistributable.

Existing split BaseLM/Acoustic GGUFs from the previous backend are incompatible with audio.cpp. They are left untouched; setup downloads the single-file GGUF instead. Existing narration, voice descriptions, reference paths and takes are retained. Reference cloning also requires the transcript of the authorized reference audio. Unsupported temperature and GPU layer controls have been removed; the engine manages memory internally. Each take launches an engine session. Use 16 diffusion steps and CFG 2.0 as a starting point.

## Releases

GitHub Actions builds Rust only. A version tag or manual release workflow produces a small portable frontend ZIP, not a compiler or CUDA bundle. The app retrieves the same verified engine and model on demand. No native inference source is built in CI.

## Upstream

- Engine distribution: https://github.com/alexturkey/voxcpm2-turkce-ses-tasarimi/releases/tag/v0.3.2
- Engine source: https://github.com/0xShug0/audio.cpp/tree/v0.7.2
- Model: https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/661a224e9d9adbd49c01626f85e426f5f425d771
- Official model: https://huggingface.co/OpenBMB/VoxCPM2

The upstream archive includes its licenses. Setup retrieves NVIDIA redistributable runtime files from NVIDIA directly. No third-party engine binaries are committed to the repository.
