<p align="center">
  <img src="assets/logo.png" alt="rafaga logo" width="144" />
</p>

<h1 align="center">ráfaga</h1>

<p align="center">
  <strong>A blazing-fast, minimalist, read-only Linux image viewer written in Rust.</strong><br/>
  Built for high-resolution <strong>Fujifilm RAW (<code>.RAF</code>) + JPEG</strong> workflows, with native <strong>PNG</strong> and <strong>WebP</strong> support.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.3.1-161618?style=flat-square" alt="version 0.3.1" />
  <img src="https://img.shields.io/badge/rust-edition%202024-161618?style=flat-square&logo=rust&logoColor=F4F1EA" alt="Rust" />
  <img src="https://img.shields.io/badge/linux-Wayland%20%7C%20X11-161618?style=flat-square" alt="Wayland & X11" />
  <img src="https://img.shields.io/badge/formats-RAF%20·%20JPG%20·%20PNG%20·%20WebP-D93829?style=flat-square" alt="Formats" />
  <img src="https://img.shields.io/badge/files-100%25%20read--only-2E7D32?style=flat-square" alt="Read-Only" />
</p>

<p align="center">
  <a href="#why-ráfaga">Why ráfaga</a> ·
  <a href="#features">Features</a> ·
  <a href="#real-world-benchmarks">Benchmarks</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#controls--shortcuts">Controls</a> ·
  <a href="#installation">Installation</a>
</p>

---

## Why ráfaga

Opening folders from modern Fujifilm cameras (such as **X100VI / X-T5 / X-H2**, 40 MP X-Trans V sensors producing ~84 MB `.RAF` files and ~25 MB `.JPG` files) in generic Linux desktop viewers often results in multi-second freezes, pinned CPUs, massive RAM spikes, or crashes:

- Opening a single `.RAF` in Gwenview reads all 84 MB and runs `libraw` full multi-pass demosaicing (**~5 seconds**, **34 CPU-seconds**, and **1.2 GB RAM** per image).
- Even opening a plain `.JPG` on an SD card with `JPG+RAF` pairs triggers Gwenview to preload the adjacent `.RAF` via `libraw`, causing **5–7 second stalls** and **1.4 GB RAM** spikes.

**`ráfaga`** (Spanish for *burst* / *gust*) solves this at the root: instant navigation, tiny memory footprint, true unbaked RAW viewing, and strict respect for your original files.

---

## Features

- **100% read-only:** files are opened strictly via `File::open`. Originals are never modified, renamed, or deleted.
- **Two-stage progressive `.RAF` decoding (real unbaked RAW, no Fujifilm film simulation baked in):**
  1. **Stage 1 (~100 ms):** parses the Fujifilm header (`0x54`/`0x58`) and seeks straight to the embedded JPEG preview for instant display.
  2. **Stage 2 (~100–200 ms warm):** decodes the **real X-Trans sensor RAW** in parallel via thread-safe `libraw_r` (~10 MP neutral RAW — sharper than a 4K display, without baked-in camera film simulations) and seamlessly swaps it in.
  3. **Press `D`:** cycle on the fly between **Fast Real RAW (~10 MP)**, **Full 1:1 RAW (40 MP)**, and **Embedded Fuji Preview**.
  4. **Crash-proof by design:** strict bounds checks on RAF headers and graceful fallback to the embedded preview if `libraw` encounters a corrupted file.
- **First-class `JPG + RAF` pairing:**
  - Automatically pairs matching stems (`DSCF1672.JPG` + `DSCF1672.RAF`) so you don't step through duplicates.
  - Press **`R`** (or click the `[JPG]` / `[RAF]` pills) to toggle instantly while preserving zoom, pan, and rotation.
  - While browsing `.JPG`s, neighboring 84 MB `.RAF` files are **never** pre-decoded in the background.
- **Zero-copy `libjpeg-turbo` (AVX2) + progressive DCT 1/2 scaling:**
  - 40 MP `.JPG` files decode natively at 1/2 DCT scale (~10 MP, ~30 ms, 1/4 RAM & VRAM) for fit-to-screen viewing and automatically upgrade to **full 40 MP 1:1** the moment you zoom past 55% (or press `1`).
  - Both `libjpeg-turbo` and `libraw_r` write pixels directly into Rust's final `Vec<Color32>` via an allocation callback — zero intermediate copies and zero redundant alpha-premultiplication loops on opaque formats.
- **Faithful GPU rendering (native OpenGL on Wayland & X11):**
  - **Hardware trilinear mipmaps (`GL_LINEAR_MIPMAP_LINEAR`):** eliminates downscale aliasing and exaggerated grain on 40 MP images at fit-to-screen zoom, while keeping untouched level-0 pixels at 100% 1:1.
  - **Zero-cost GPU EXIF & manual rotation (0 ms, 0 bytes copied on CPU):** portrait images never allocate or rotate pixels on the CPU.
- **Native PNG & WebP support** with a subtle dark checkerboard backdrop for transparent images.
- **Async directory scanning & lean cache:** displays the target file immediately even on SD cards with thousands of files, capped at **220 MiB RAM** and **4 GPU textures**.
- **Native Fujifilm Film Simulation Recipe inspector (`P`):** reads the `FUJIFILM` EXIF `MakerNote` (0 ms overhead) on both `.JPG` and `.RAF` files to display Film Simulation (Classic Negative, Reala Ace, Nostalgic Neg, Acros, Classic Chrome, etc.), Dynamic Range, White Balance + R/B shift, Highlight/Shadow tone, Color, Sharpness, High ISO NR, Clarity, Grain, and Color Chrome effects.
- **Distraction-free UI (clean canvas by default):** all overlays (counter, rotate buttons, EXIF bar, and shortcut legend) start hidden — press **`H`** to toggle the entire HUD on or off, **`I`** for the bottom EXIF bar, and **`P`** for the Fujifilm recipe card.

---

## Real-world Benchmarks

Measured on **Linux / KDE Plasma (Wayland)** using a real **Fujifilm X100VI** SD card (`DCIM/102_FUJI`):

- **SD card dataset:** **1,342 files (71 GB)** — 669 `JPG+RAF` pairs (`DSCF1678.RAF` **83.6 MB** + `DSCF1678.JPG` **24.8 MB**, `7728×5152` = 40 MP).
- **4K extras:** real `3840×2560` PNG and WebP images.
- **Methodology:** end-to-end wall time from Wayland process launch until file read, decode, GPU upload with trilinear mipmaps, and CPU + I/O idle settle (median of 3 warm runs; cold SD card runs also included).

```mermaid
xychart-beta
    title "End-to-End Open & Load Time (ms, lower is better)"
    x-axis ["84MB RAF (SD)", "25MB JPG 40MP (SD)", "4K PNG", "4K WebP"]
    y-axis "Milliseconds (ms)" 0 --> 5200
    bar "rafaga v0.3" [286, 375, 183, 314]
    bar "Gwenview 26.08" [4982, 5026, 539, 589]
```

### 1. `ráfaga v0.3` vs `Gwenview 26.08.3` (median of 3 warm runs)

| Scenario | Viewer | Wall Time | Total CPU (all cores) | Peak RAM (`VmHWM`) | `ráfaga v0.3` Gain |
| --- | --- | ---: | ---: | ---: | --- |
| **83.6 MB `.RAF` real RAW (SD, 1,342 files)** | **`ráfaga v0.3`** | **286 ms** *(real RAW + paired JPG + ±1)* | **830 ms** | **477 MB** | **17.4× faster** · **40.6× less CPU** · **2.5× less RAM** |
| **83.6 MB `.RAF` real RAW (SD, 1,342 files)** | `Gwenview` | 4,982 ms | 33,700 ms | 1,175 MB | — |
| **24.8 MB `.JPG` 40 MP (SD, 1,342 files)** | **`ráfaga v0.3`** | **375 ms** *(with ±1 prefetch)* | **610 ms** | **391 MB** | **13.4× faster** · **56.1× less CPU** · **3.6× less RAM** |
| **24.8 MB `.JPG` 40 MP (SD, 1,342 files)** | `Gwenview` | 5,026 ms | 34,240 ms | 1,409 MB | — |
| **4K PNG (`3840×2560`, solo)** | **`ráfaga v0.3`** | **183 ms** | **180 ms** | **215 MB** | **2.9× faster** |
| **4K PNG (`3840×2560`, solo)** | `Gwenview` | 539 ms | 450 ms | 232 MB | — |
| **4K WebP (`3840×2560`, solo)** | **`ráfaga v0.3`** | **314 ms** | **310 ms** | **217 MB** | **1.9× faster** |
| **4K WebP (`3840×2560`, solo)** | `Gwenview` | 589 ms | 420 ms | 230 MB | — |

### 2. Optimization Impact: `v0.2` → `v0.3` (same SD card files)

| Scenario | `v0.2` (`zune-jpeg` + CPU EXIF rotate) | `v0.3` (zero-copy AVX2 + DCT 1/2 + GPU EXIF) | `v0.2 → v0.3` Delta |
| --- | ---: | ---: | --- |
| **83.6 MB `.RAF` real RAW (SD)** | 484 ms · 1,490 ms CPU · 818 MB RAM | **286 ms · 830 ms CPU · 477 MB RAM** | **−41% time · −44% CPU · −42% RAM** |
| **24.8 MB `.JPG` 40 MP (SD)** | 542 ms · 1,020 ms CPU · 904 MB RAM | **375 ms · 610 ms CPU · 391 MB RAM** | **−31% time · −40% CPU · −57% RAM** |

### 3. Embedded Preview Mode (`D`) & Cold SD Card Launch

When using embedded preview mode (reading only the ~5.3 MB 13 MP embedded JPEG inside an 83.3 MB `.RAF`) and measuring cold first-open directly from the SD card:

| Scenario | Viewer | Cold Open (SD) | Warm Median | Read I/O | Difference |
| --- | --- | ---: | ---: | ---: | --- |
| **83 MB `.RAF` (solo, preview)** | **`ráfaga`** | — | **143 ms** | **5.5 MB** | **32× faster** · **15× less I/O** |
| **83 MB `.RAF` (solo)** | `Gwenview` | — | 4,581 ms | 84.6 MB | — |
| **83 MB `.RAF` (SD 1,342, preview)** | **`ráfaga`** | **418 ms** | **266 ms** | **41.3 MB** | **21× faster** (warm) · **14.6×** (cold) |
| **83 MB `.RAF` (SD 1,342)** | `Gwenview` | 6,116 ms *(100.7 MB SD read)* | 5,577 ms | 111.3 MB | — |
| **25 MB `.JPG` (SD 1,342)** | **`ráfaga`** | **500 ms** | **464 ms** | **80.2 MB** | **10.8× faster** (warm) · **14.5×** (cold) |
| **25 MB `.JPG` (SD 1,342)** | `Gwenview` | 7,243 ms | 5,002 ms | 111.1 MB | — |

### Why is it so much faster?

1. **Progressive demosaicing vs brute force:** Gwenview invokes `libraw` in full 40 MP multi-pass demosaicing (~34 CPU-seconds) on every `.RAF`. `ráfaga` displays the embedded preview instantly and decodes the real RAW in parallel using fast half-size mode (~10 MP, ~99 ms warm) or linear full-res (40 MP, ~428 ms warm).
2. **`.RAF` isolation while browsing `.JPG`:** opening a `.JPG` in a `JPG+RAF` folder causes Gwenview to preload the adjacent `.RAF` (5 s / 1.4 GB RAM). `ráfaga` only prefetches lightweight neighbors and the 5 MB paired preview.
3. **True zero-copy + GPU pipeline:** `libjpeg-turbo` (AVX2) and `libraw_r` write straight into the final `Vec<Color32>` via callback, EXIF rotation runs via GPU UVs at 0 ms, and 40 MP JPEGs decode at 1/2 DCT scale until you zoom in.

---

## Architecture

```mermaid
flowchart LR
    SD["File on Disk / SD Card<br/>(100% read-only)"] -->|"JPG / RAF preview"| J["libjpeg-turbo (AVX2)<br/>DCT 1/2 or 1:1 zero-copy"]
    SD -->|"RAF real RAW"| R["libraw_r (thread-safe)<br/>10 MP fast or 40 MP linear"]
    SD -->|"PNG / WebP"| I["image crate<br/>RGBA with alpha"]
    J --> C["Bounded LRU Cache<br/>(220 MiB · 2 workers)"]
    R --> C
    I --> C
    C --> G["OpenGL (eframe / glow)<br/>4 textures · trilinear mipmaps · GPU UV rotation"]
```

| File | Responsibility |
| --- | --- |
| [`src/main.rs`](src/main.rs) | CLI entry point, Wayland/X11 viewport setup, and embedded app icon |
| [`src/app.rs`](src/app.rs) | GPU rendering, trilinear mipmaps, cursor-anchored zoom, UV rotation, HUD, and side legend |
| [`src/decoder.rs`](src/decoder.rs) | Surgical `.RAF` header extractor, EXIF (`kamadak-exif`), progressive JPEG, real RAW, PNG, and WebP |
| [`src/native_decoders.c`](src/native_decoders.c) | Safe zero-copy C shim (`setjmp` + direct `Vec<Color32>` allocator callback) for `libjpeg-turbo` and `libraw_r` |
| [`src/cache.rs`](src/cache.rs) | 2-worker priority pool with generation cancellation, on-demand upgrades, and bounded LRU eviction |
| [`src/library.rs`](src/library.rs) | Async directory scan, natural sort, `JPG+RAF` pairing, and folder filter modes |

---

## Controls & Shortcuts

All UI overlays start **hidden by default** for a completely distraction-free view — press **`H`** (or `?`) to show or hide the entire HUD (top bar, EXIF bar, and compact shortcut legend).

| Input | Action |
| --- | --- |
| `←` / `→`, `Backspace` / `Space`, `PgUp` / `PgDn` | Previous / next photo |
| `Home` / `End` | First / last photo |
| `R` or click `[JPG]` / `[RAF]` | Toggle between `.JPG` and `.RAF` on pairs (preserves zoom, pan & rotation) |
| `D` or click RAW badge | Cycle `.RAF` mode: *Fast Real RAW (~10 MP)* → *Full 1:1 RAW (40 MP)* → *Fuji Preview* |
| `P` or click `● Film Sim` pill | Toggle Fujifilm Recipe card (shown whenever EXIF MakerNote contains recipe data) |
| `M` | Cycle folder filter: *Grouped (JPG+RAF)* → *All* → *JPG only* → *RAF only* |
| `[` / `]` (or `,` / `.`) and `↺` / `↻` buttons | Rotate view 90° on GPU (visual only, never modifies files) |
| Mouse wheel / `+` / `-` | Smooth cursor-anchored zoom (auto-upgrades 40 MP JPEGs to 1:1 past 55%) |
| Left-click drag | Pan image |
| `0` or `F` | Fit to window |
| `1` | 100% zoom (1:1 actual pixels) |
| `F11` or double-click | Toggle fullscreen |
| `I` | Toggle bottom EXIF bar |
| `H` or `?` | Toggle all UI overlays (hidden by default) |
| `Esc` or `Q` | Quit |

---

## Installation

### 1. System dependencies

`ráfaga` compiles a small C shim against your system's `libjpeg-turbo` and `libraw` libraries (so you need Rust, a C compiler, and the development headers):

- **Arch / CachyOS / Manjaro:**
  ```bash
  sudo pacman -S rust base-devel libjpeg-turbo libraw
  ```
- **Fedora:**
  ```bash
  sudo dnf install rust cargo gcc libjpeg-turbo-devel LibRaw-devel
  ```
- **Debian / Ubuntu:**
  ```bash
  sudo apt install cargo build-essential libjpeg-turbo8-dev libraw-dev
  ```
- **openSUSE Tumbleweed / Leap:**
  ```bash
  sudo zypper install rust cargo gcc libjpeg8-devel libraw-devel
  ```

### 2. Quick install (recommended)

```bash
git clone https://github.com/AlPeFe/rafaga.git
cd rafaga

# Build & install binary, icon, and desktop entry into ~/.local
./install.sh

# Or also register rafaga as your default viewer for RAF, JPEG, PNG, and WebP:
./install.sh --default
```

> Make sure `~/.local/bin` is in your `$PATH` (e.g., `export PATH="$HOME/.local/bin:$PATH"` in `~/.bashrc` or `~/.zshrc`). Desktop launchers use the full path automatically so double-clicking files in Dolphin / Nautilus works out of the box.

### 3. Manual install

```bash
git clone https://github.com/AlPeFe/rafaga.git
cd rafaga
cargo build --release

mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/512x512/apps
install -m 755 target/release/rafaga ~/.local/bin/rafaga
install -m 644 assets/logo.png ~/.local/share/icons/hicolor/512x512/apps/rafaga.png
sed "s|^Exec=.*|Exec=$HOME/.local/bin/rafaga %f|" assets/rafaga.desktop > ~/.local/share/applications/rafaga.desktop
update-desktop-database ~/.local/share/applications
```

### 4. Set (or revert) default image viewer (`xdg-mime`)

Associate **only Fujifilm `.RAF`** (keeping your existing viewer for other formats), or **all supported formats**:

```bash
# Fujifilm RAF only
xdg-mime default rafaga.desktop image/x-fuji-raf

# All supported formats
xdg-mime default rafaga.desktop image/x-fuji-raf
xdg-mime default rafaga.desktop image/jpeg
xdg-mime default rafaga.desktop image/png
xdg-mime default rafaga.desktop image/webp
```

Verify active associations:

```bash
xdg-mime query default image/x-fuji-raf
xdg-mime query default image/jpeg
```

Revert back to Gwenview (KDE) or Loupe (GNOME) at any time:

```bash
# KDE Plasma
xdg-mime default org.kde.gwenview.desktop image/jpeg
xdg-mime default org.kde.gwenview.desktop image/x-fuji-raf

# GNOME
xdg-mime default org.gnome.Loupe.desktop image/jpeg
```

### 5. CLI usage

```bash
rafaga photo.RAF               # Open a Fujifilm RAF (auto-pairs with photo.JPG if present)
rafaga photo.JPG               # Open a JPEG (auto-pairs with photo.RAF if present)
rafaga /path/to/folder_or_SD/  # Browse an entire folder or SD card
rafaga --help                  # Show CLI flags and shortcuts
```

### 6. Updating & uninstalling

```bash
# Update to latest master
git pull && ./install.sh

# Uninstall binary, icon, and desktop entry
./install.sh --uninstall
```
