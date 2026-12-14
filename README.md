# Phonthera

Local VoxCPM2 voice design, cloning and experimental audio-driven avatar animation in a dark Rust desktop application. No Python, CUDA Toolkit, CMake, or API key required.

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

Existing split BaseLM/Acoustic GGUFs from the previous backend are incompatible with audio.cpp. They are left untouched; setup downloads the single-file GGUF instead. Existing narration, voice descriptions, reference paths and takes are retained. Reference-conditioned expressive cloning does not require a transcript; continuation cloning requires the exact transcript. Unsupported temperature and GPU layer controls have been removed; the engine manages memory internally. Each take launches an engine session. Use 16 diffusion steps and CFG 2.0 as a starting point.

## Avatar animation (experimental)

Open **Avatar** in the header. Select a frontal reference portrait with a closed mouth, and either select a narration take in Narration or import a mono/stereo WAV. Choose the renderer and backend, click **Install avatar runtime**, then generate. The result is saved in `avatars/job-*/animation.*`; **Play video** uses the local FFplay window, and **Export** copies the rendered format. Choose MP4, WebM, or GIF before generation.

- Default: full-quality F32 TalkingHead renderer, Vulkan, 768px longest edge, restrained head motion, native blinking/gaze, 30 FPS export.
- Native animation is 25 FPS. FFmpeg resamples the output timeline to 25/30/60 FPS; this is not optical-flow interpolation or new neural motion. GIF timing is quantized to centiseconds and GIF has no audio.
- For a transparent facecam overlay use a portrait with a solid green backdrop or a transparent PNG, then select WebM (VP9 alpha) or GIF (binary transparency) and enable chroma key. Arbitrary-scene matting is not provided.
- Emotion category and fade duration are exposed; the upstream CLI does not expose continuous expression intensity or independent body breathing control.
- Offline (default) and Streaming inference modes have no fixed 30-second or 3 GB cap. Offline retains full audio context and may consume more RAM/VRAM; choose Streaming to reduce memory pressure. Phonthera estimates temporary RGB frame storage from duration and resolution, checks available disk space, and reserves 1 GiB of free space. The six-digit frame index limits a single render to roughly 11 hours in theory; practical limits are storage and inference throughput. Raw frames remain on disk until export. GIF export uses a two-pass palette pipeline to avoid buffering the entire clip. Automatic prosody gestures are supported at any duration in Offline mode; they are disabled in Streaming mode. Blinking, lip sync and normal head motion remain available. Portrait aspect ratio is retained; face-rendering resolution is model-defined.
- Avatar jobs and speech jobs cannot run concurrently. No Python or paid service is used.
- Windows CUDA 12.4 release includes SM 6.1 PTX; GTX 1070 end-to-end animation and VRAM use have not been validated. Vulkan portable is the conservative default and CPU is a slow fallback. Do not infer render speed from the output FPS.
- Only the initial installation/repair needs internet. The installer pins audio.cpp v0.9.7 and FFmpeg 9.1 archive SHA-256 digests, resolves the publisher's model LFS SHA-256 at first install, and locks the exact Hugging Face revision for subsequent repair. Existing TTS runtime is untouched.

Manual setup (PowerShell): `./setup-avatar.ps1 -Backend Vulkan -Quality full`. Use `CUDA` or `CPU` instead when appropriate, or `realtime` for the reduced renderer. Re-run setup to repair a missing file. Upstream models are available under Apache-2.0 with third-party notices; original input images/audio must also be appropriately licensed. FFmpeg is downloaded separately as an external GPL-capable executable, with its notices.

### Selection and verification

The native [audio.cpp TalkingHead port](https://github.com/0xShug0/audio.cpp/blob/v0.9.7/docs/models/talkinghead.md) uses Ampixa's distilled Ditto motion generator and LivePortrait-derived renderer, using MediaPipe face detection instead of noncommercial InsightFace model assets. [Ampixa NOTICE](https://github.com/Ampixa/talkinghead/blob/main/NOTICE) identifies the Apache-2.0 and MIT components. [GGUF models](https://huggingface.co/audio-cpp/TalkingHead-GGUF) contain full and reduced renderer variants. The release is pinned because the existing VoxCPM2 runtime predates native TalkingHead.

LivePortrait alone requires driving motion/video; its original InsightFace assets restrict commercial use. MuseTalk 1.5 is useful for lip dubbing, not complete still-photo motion, and its authors note third-party and dataset commercialization issues. SadTalker provides audio-driven motion but requires an older Python stack. Ampixa's Python TensorRT path is not a verified Pascal deployment; native GGML avoids that dependency. Original Ditto and heavier video diffusion models were not selected because memory and deployment constraints are more restrictive.

The feature is experimental until the actual portrait-to-video path is tested on target hardware. The app checks raw frame continuity and dimensions, duration alignment and complete FFmpeg decode before reporting success. These checks are not measurements of phoneme accuracy or perceptual realism. No claim of native 30 FPS, perfect identity preservation, commercial rights to user content, or real-time Pascal throughput is made.

## Releases

GitHub Actions builds Rust only. A version tag or manual release workflow produces a small portable frontend ZIP, not a compiler or CUDA bundle. The app retrieves the same verified engine and model on demand. No native inference source is built in CI.

## Upstream

- Engine distribution: https://github.com/alexturkey/voxcpm2-turkce-ses-tasarimi/releases/tag/v0.3.2
- Engine source: https://github.com/0xShug0/audio.cpp/tree/v0.7.2
- Model: https://huggingface.co/audio-cpp/audio.cpp-gguf/tree/661a224e9d9adbd49c01626f85e426f5f425d771
- Official model: https://huggingface.co/OpenBMB/VoxCPM2

The upstream archive includes its licenses. Setup retrieves NVIDIA redistributable runtime files from NVIDIA directly. No third-party engine binaries are committed to the repository.
