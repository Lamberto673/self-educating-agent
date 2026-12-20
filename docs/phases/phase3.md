# Phase 3 — Hardware Probe & Local Vision Sidecar (`kennari-vision`)

**Goal:** Add a hardware-adaptive local VLM sidecar ("Eyes") that auto-scales to the user's GPU/VRAM (from RTX 3050 laptops to high-VRAM workstations) so Kennari can inspect web UIs and screenshots without burning cloud image tokens.

**Prerequisite:** Phase 2 complete.

## Checklist

### 1. Hardware Profiler (`crates/kennari-vision/src/probe.rs`)
- [x] Detect GPU name and VRAM via `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits`, plus AMD ROCm/sysfs fallback, Apple Silicon unified memory (`sysctl`), and system RAM (`sysinfo`).
- [x] Map detected VRAM to an Ollama VLM tier:
  - `< 4 GB` (CPU/iGPU): `qwen3-vl:2b`
  - `4–7 GB` (e.g., GTX 1650 / RTX 3050): `qwen3-vl:4b` (or `qwen2.5vl:3b` for UI coordinates)
  - `8–15 GB` (e.g., RTX 3060/4060/4070): `qwen3-vl:8b`
  - `16 GB+` (e.g., RTX 3090/4090/5090): `qwen3-vl:32b`
- [x] Emit `HardwareProfile` on daemon start and support `/hardware`, `/vision <model>`, and `/vision off` commands in `kennari-cli`.

### 2. Ollama VLM Client (`crates/kennari-vision/src/client.rs`)
- [x] Check if local Ollama is reachable (`http://127.0.0.1:11434`) and whether the selected model is pulled.
- [x] Provide a clear setup hint (or optional pull prompt) if Ollama or the model is missing—never crash or block text-only coding.
- [x] Send base64 screenshot + structured prompt; return compact JSON observation (`visible_text`, `layout_issues`, `interactive_elements: [{ label, x, y }]`).

### 3. Headless Screenshot Tool (`inspect_screen`)
- [x] Add `inspect_screen(target, prompt)` in `kennari-exec` capturing a live URL (e.g., `http://localhost:3000`) via headless Chromium/Playwright when available.
- [x] Wire `inspect_screen` into the brain loop: **Brain** writes/starts app → **Eyes** reads screenshot → **Brain** patches CSS/layout issues.
- [x] Show eyes tier in `kennari-cli` footer (`eyes: qwen3-vl:4b` or `eyes: off`).

### 4. Verification
- [x] Unit tests for VRAM tier selection across all 4 hardware tiers.
- [x] Smoke test inspecting a local HTML/Next.js page served via `run_background`.
