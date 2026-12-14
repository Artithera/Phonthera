# Phonthera

Local voice design and cloning with a dark Rust/egui desktop interface and native VoxCPM2 GGUF inference. No Python, PyTorch, API key or CUDA Toolkit is needed to run a packaged release.

## Portable Windows release

Download `Phonthera-windows-x64-cuda.zip` from this project's GitHub Releases for supported NVIDIA GPUs (including GTX 1070), or use the `vulkan` or `cpu` variant. Extract the entire archive into a writable directory, launch `Phonthera.exe`, and click **Download engine and models** when prompted. The engine is already bundled; only model weights are downloaded. Keep `setup.ps1` and the `backend/` directory alongside the executable. Generation is offline after setup.

The CUDA variant bundles CUDA 12.9 redistributable DLLs and includes SM 6.1 device code. A suitable NVIDIA driver is still required; Vulkan needs a Vulkan-capable driver. CPU has no GPU requirement. The release build has not been validated on a physical Pascal GPU yet.

## Updating an existing source checkout

Extract the update archive into your existing Phonthera project root, overwriting the files. Do not remove your existing `models/` or `takes/`. Commit and push to your GitHub repository. The **Portable Windows release** workflow runs when a version tag is pushed, or can be run manually from Actions with a new version tag. It compiles the backend in CI, builds the Rust app, and publishes the portable ZIP and backend-only ZIP for CUDA, Vulkan and CPU, with SHA-256 sidecars. Use a public GitHub repository for unauthenticated release downloads. Private repositories can use locally downloaded backend archives.

From Git Bash/UCRT64, after committing the patch to a configured GitHub repository:

```bash
git push origin HEAD
git tag v0.1.1
git push origin v0.1.1
```

Once the workflow has published the release, download the portable CUDA archive from Releases. No local compilation is needed. If using the existing source tree instead, install just the prebuilt inference engine and model files:

```bash
powershell.exe -NoProfile -ExecutionPolicy Bypass -File ./setup.ps1 -Backend CUDA
```

Setup detects the GitHub origin by default, or accepts `-Repository OWNER/REPO`, `-ReleaseTag v0.1.1`, or `-BackendZip PATH` (a backend-only archive from a trusted release). `-Backend Auto` selects CUDA on recognized NVIDIA architectures when `nvidia-smi` is available, otherwise CPU; Vulkan is an explicit alternative. `-SkipModels` retains the current weights; `-SkipBackend` downloads models only. If a matching backend is already installed, setup reuses it. A local source build of the Rust GUI remains optional via `build.ps1` and requires Rust and a Windows linker, not a CUDA SDK.

## Using Phonthera

- Enter narration and an unrestricted natural-language voice description. The AnimeHub example remains the default.
- Optionally supply an authorized reference WAV for cloning.
- Start with 10 diffusion steps, CFG 2.0 and GPU layers -1. Reduce layers or select CPU only if VRAM is insufficient. Use the CPU release if the CUDA backend cannot initialize.
- Preview, export WAV and reuse seeds. Each generation launches a fresh engine process; persistent GPU residency is not implemented.
- Model downloads are resumable and existing completed files are retained.

## Sources

- CLI: https://github.com/tc-mb/llama.cpp-omni/blob/master/tools/omni/voxcpm2/README.md
- GGUF weights (pinned revision): https://huggingface.co/DennisHuang648/VoxCPM2-GGUF/tree/f0471be7aaad1399cac7978909fcc40d96e017d3
- Official model: https://huggingface.co/OpenBMB/VoxCPM2

Release CI records the upstream commit and bundles its license. The update ZIP contains source changes only, not binaries. The workflow must complete successfully before its new release download URLs will exist. Windows builds, first-launch setup and end-to-end synthesis have not been tested in the authoring environment.
