# victory-4050

A 6 GB VRAM–optimized fork of [**larp**](https://github.com/gamingwithhomie/larp) (originally derived from [VIctory](https://github.com/Marvisak/VIctory)), tuned specifically to run the Xbox Series S compatibility target smoothly on **6 GB NVIDIA RTX 4050 Laptop GPUs** (`~5,152 MiB` Windows DXGI local VRAM budget) **without dropping shaders or degrading graphics quality**.

> **Disclaimer:** This repository contains no game files, binaries, or assets. You must supply your own copy of the title. Not affiliated with or endorsed by the title's developer or publisher.

---

## Verified Performance (RTX 4050 Laptop 6 GB)

Tested on Windows 11 with an NVIDIA GeForce RTX 4050 Laptop GPU (`6,141 MiB` physical / `5,152 MiB` DXGI local budget), DLSS Preset M (`960×544 → 1920×1080`), full textures, and all shaders enabled:

| Profile | In-Game FPS | GPU Utilization | VRAM Usage | Visuals & Stability |
|---|---|---|---|---|
| Stock unoptimized baseline | `5–12 fps` | Thrashing | `~11 GB` (OOM) | Crashes / severe paging |
| **1080p Native** (`LARP_FRAME_GENERATION=off`) | **`22–25.3 fps`** | `82–89%` | **`~4.8–5.4 GB`** | Zero stalls, full interiors & NPCs |
| **1080p + MVFG 2×** (`LARP_FRAME_GENERATOR=mvfg`) | **`38–44+ fps` displayed** (`19–22` base) | `70–85%` | **`+17 MiB` over native** | Smooth motion, crisp visuals |

---

## What Changed for 6 GB GPUs (Zero-Compromise)

All optimizations automatically activate on GPUs with `≤ 6.5 GiB` DXGI local VRAM budget while preserving stock defaults on 12 GB+ cards (verified by **73 `larp-gpu` + 80 `larp-hle` unit & regression tests passing**):

- **Low-Latency Keyboard & Mouse Aiming (`gameinput.rs`, `mouse.rs`, `taps.rs`, `mousehook.rs`):**
  - Focused keyboard & mouse poll at **`2 ms`** (4× faster than stock `8 ms`; gamepads/rumble remain at `8 ms`), with layout-cached scancodes.
  - Captures short aim/fire button taps (`LMB`/`RMB`) between polls so rapid clicks in action scenes are never dropped.
  - Per-packet `100 ms` aging in `mousehook.rs` discards stale motion during a frame hitch while preserving fresh aiming adjustments.
- **Texture & Heap Granularity (`texheap.rs`, `d3d12ma/shim.cpp`, `mips.rs`, `cardmem.rs`):**
  - Adaptive `16 MiB` main / `8 MiB` 4 KiB-small D3D12MA texture heaps (down from `64 MiB`).
  - Proactive idle kept-mip eviction one heap block earlier on low-VRAM GPUs, preferring whole heaps of zero-user textures (`-300 MiB` peak VRAM verified on 11,000-draw scenes).
  - Fixed failed/incomplete mip residency reporting (`crates/larp-gpu/src/mips.rs` & `apps/larp/src/mips.rs`) so transient allocation failures never mark missing textures as resident and always retry cleanly.
  - Preserves the stock Series S `3,977 MiB` guest streaming pool so mission interiors and NPCs/cops never starve.
- **Shadow Mirror & Buffer Management (`shadow.rs`, `heaps.rs`, `memory.rs`):**
  - Unified VRAM cap (`512 MiB` on 6 GB) shared across card-side shadow mirrors and hash buffers, with dynamic hot-set reclamation & promotion.
  - `32 MiB` `Kind::Card` buffer heaps (down from `128 MiB`) with pressure-aware spare retention, plus a `32 MiB` low-VRAM idle GPU scratch cap (returning up to `96 MiB`).
- **Geometry, Aliasing & Sparse Residency (`pieces.rs`, `poolheap.rs`, `sparse.rs`, `resource.rs`):**
  - Refcounted deduplication for exact and 256-byte aligned subranges of immutable `Kind::Placed` vertex/index buffers.
  - Separated staging reservations from queued upload bytes in `pieces.rs` to eliminate 1-second upload backpressure freezes during geometry bursts.
  - 3-order alias-pool bin packing + late-placement reuse.
  - `1 MiB` sparse geometry chunks (down from `4 MiB`), coalesced tile updates, adaptive idle unmapping, and `ID3D12Device1::SetResidencyPriority` on hot render targets.
- **Ray Tracing & Post-FX (`rt.rs`, `dlssfg.rs`, `mvfg.rs`, `copyback`):**
  - Automatic post-build compaction of static rehydrated BLAS on low-VRAM GPUs with retry on transient OOM, bounded scratch reuse, and `256 KiB` positions-pool chunks.
  - Written-range-only copyback staging and lazy FrameGen/Sharpen/HUD-less cleanup.
- **Frame Pacing & Queue Throughput (`host.rs`, `queues.rs`):**
  - Adaptive forced GPU sweep drain (`15 s` with headroom / `5 s` under pressure) that skips full-GPU drains when nothing is eligible to reclaim.
  - Skips cross-queue `Touch::of` resource map construction in `LARP_ONE_QUEUE=1` mode and splits disjoint heap/owned-buffer copies ahead of pending sparse tile-mapping waits in `small_and_heap_send`.

---

## Quick Start (Windows / RTX 4050 6 GB)

### 1. Prerequisites
- **NVIDIA Shader Heap Profile (Admin PowerShell, run once):**
  ```powershell
  .\target\release\larp.exe nv-profile --mb 1024
  ```
- **Force Discrete GPU (Optimus Laptops):** Set `larp.exe` to **High Performance** in Windows Graphics Settings (`GPU Preference = 2`).
- **Runtime DLLs next to `larp.exe`:**
  - `D3D12\D3D12Core.dll` (DirectX 12 Agility SDK 1.620+)
  - `dlss\nvngx_dlss.dll` (DLSS Preset M)
  - `shader-replace\` folder (via `LARP_SHADER_REPLACE`)

### 2. Build from Source
```powershell
$env:CARGO_BUILD_JOBS = '4'
cargo test -p larp-gpu --lib -- --test-threads=1
cargo build --release -p larp
```

### 3. Run (Recommended: 1080p + DLSS + MVFG 2×)
```powershell
$env:LARP_SHADER_REPLACE    = 'C:\path\to\larp\target\shader-replace'
$env:LARP_DLSS_PATH         = 'C:\path\to\larp\target\release\dlss'
$env:LARP_RESOLUTION        = '1920x1080'
$env:LARP_FRAME_RATE        = '60'
$env:LARP_ONE_QUEUE         = '1'
$env:LARP_UPSCALER          = 'dlss'
$env:LARP_UPSCALER_SCALE    = '0.5'
$env:LARP_TEXTURE_DETAIL    = 'full'
$env:LARP_FRAME_GENERATOR   = 'mvfg'
$env:LARP_FRAME_GENERATION  = '2x'
$env:LARP_REFLEX            = 'on'
$env:LARP_PIPELINE_WAIT_MS  = '0'
$env:LARP_PRELOAD_THREADS   = '4'
$env:LARP_CONTROLS          = 'mnk'
$env:LARP_PROMPTS           = 'keys'
$env:LARP_MOUSE_CAMERA      = 'direct'
$env:LARP_KEYBOARD_DRIVING  = '1'
$env:LARP_DISPLAY_MODE      = 'borderless'
$env:LARP_SKIP_BINK         = '1'
& '.\target\release\larp.exe' run 'C:\path\to\game_scarlett_master.exe' --console series-s --execute
```

> **Lowest Input Latency (Native 1080p, 22–25 fps):** Change `$env:LARP_FRAME_GENERATION = 'off'`.

---

## Default Keyboard & Mouse Controls (`LARP_CONTROLS=mnk`)

| Action | Mouse / Keyboard |
|---|---|
| Move / Drive | `W` `A` `S` `D` |
| Shoot / Gas (RT) | `LMB` or `X` |
| Aim / Brake (LT) | `RMB` or `Z` |
| Sprint / Confirm (A) | `Shift` / `Enter` |
| Jump / Melee (X) | `Space` |
| Reload / Cancel (B) | `R` / `Backspace` |
| Enter Vehicle (Y) | `F` |
| Interact | `E` |
| Weapon Wheel (LB) / Cover (RB) | `Tab` / `Q` |
| Crouch (LS) / Look Behind (RS) | `Ctrl` / `C` / `MMB` |
| Pause / Map | `P` / `M` (`Esc` back) |
| Larp Overlay Menu | `F10` |

---

## Automated 6 GB Verification Harness

Run the built-in 6 GB parameter audit and live benchmark script:
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\vram_bench.ps1 -RunGame
```

---

## Upstream Documentation & Credits

Full upstream guides remain available in [`docs/`](docs/):
- [Setup & Quick Start](docs/setup-and-quickstart.md)
- [Controls & Input](docs/controls-and-input.md)
- [Environment Variables](docs/environment-variables.md)
- [Troubleshooting & Crashes](docs/troubleshooting-and-crashes.md)

Based on [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp) and [Marvisak/VIctory](https://github.com/Marvisak/VIctory).
