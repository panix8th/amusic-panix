# PERF (memory and frame times)

- MB means MiB.
- **Private WS** is the private working set: Task Manager's "Memory" column, from `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize`.
- **WS** is the full working set, including shared pages.
- **Commit** is private bytes.
- Every result file names the OS it was measured on.

> **No Windows numbers yet.** The session that built the spike had no Windows PC attached. Every Windows cell below reads *pending* until `spike\tools\run-phase0.ps1` has run on your PC (see SETUP.md). The only real numbers here come from the Linux test harness, in their own section at the end. They are **not** Windows numbers and must not be compared with the budget.

## Budget (SPEC) and status

| Scenario | Target | Measured (Windows) | Status |
| --- | --- | --- | --- |
| Companion Mode, window open, browsing | tempo.exe under 80 MB, no WebView processes | pending | — |
| Companion Mode, minimized to tray | tempo.exe under 40 MB | pending | — |
| Built-in Mode, minimized to tray, playing | tempo.exe under 40 MB, engine as low as WebView2 allows | pending | — |
| Built-in Mode, window open, 20k-song library | tempo.exe under 120 MB including artwork cache | pending | — |

How the spikes map onto tempo.exe (filled in after the Windows run):

- **UI + library + artwork:** `spike-ui` phases "startup", "albums", "tray A/B".
- **API client** (reqwest + tokio + SChannel): `spike-api` memory checkpoints.
- **Companion reader:** `spike-companion probe` ("reader" row).
- **Built-in engine:** every WebView2 process in `spike-engine play`. That is the part to budget separately.

## Windows: Built-in engine, per process and scenario (`spike-engine play`)

Private WS in MB, median of several samples. The host row is the spike's own process (no UI).

| Process | Idle | Playing hidden | Playing visible | Hidden again | Hidden + Low | Paused |
| --- | --- | --- | --- | --- | --- | --- |
| host | pending | pending | pending | pending | pending | pending |
| browser (msedgewebview2) | pending | pending | pending | pending | pending | pending |
| renderer | pending | pending | pending | pending | pending | pending |
| gpu | pending | pending | pending | pending | pending | pending |
| utility: audio | pending | pending | pending | pending | pending | pending |
| utility: network | pending | pending | pending | pending | pending | pending |
| utility: storage / other | pending | pending | pending | pending | pending | pending |
| crashpad | pending | pending | pending | pending | pending | pending |
| **engine total** | pending | pending | pending | pending | pending | pending |

## Windows: browser arguments, one at a time (`spike-engine memexp`)

Engine private WS while playing hidden, against a baseline measured at the start and at the end. Noise is the difference between those two baselines.

| Experiment | Arguments | Engine MB | vs baseline | DRM playback | Keep |
| --- | --- | --- | --- | --- | --- |
| baseline | — | pending | — | pending | — |
| disable-gpu | `--disable-gpu` | pending | pending | pending | pending |
| disable-gpu-swrast | `--disable-gpu --disable-software-rasterizer` | pending | pending | pending | pending |
| in-process-gpu | `--in-process-gpu` | pending | pending | pending | pending |
| audio-in-process | `--disable-features=AudioServiceOutOfProcess` | pending | pending | pending | pending |
| no-spare-renderer | `--disable-features=SpareRendererForSitePerProcess` | pending | pending | pending | pending |
| renderer-limit-1 | `--renderer-process-limit=1` | pending | pending | pending | pending |
| low-end-device | `--enable-low-end-device-mode` | pending | pending | pending | pending |
| no-site-isolation-trials | `--disable-site-isolation-trials` | pending | pending | pending | pending |
| no-background-networking | `--disable-background-networking` | pending | pending | pending | pending |
| no-component-update (risky) | `--disable-component-update` | pending | pending | pending | not without proof |
| no-hw-media-keys | `--disable-features=HardwareMediaKeyHandling` | pending | pending | pending | pending |
| no-ms-extras | `--disable-features=msSmartScreenProtection,msWebOOUI,msPdfOOUI` (Edge feature names unverified; ignored if unknown) | pending | pending | pending | pending |
| jitless | `--js-flags=--jitless` | pending | pending | pending | pending |
| winners combined | merged by `browser_args::merge` | pending | pending | pending | pending |
| baseline-end (noise) | — | pending | — | pending | — |

## Windows: 65-minute hidden playback (`spike-engine soak`)

| Minute | State | Position advancing | Engine MB | Host MB |
| --- | --- | --- | --- | --- |
| 1, 10, 30, 60, 65 | pending | pending | pending | pending |

Stalls, unexpected pauses, engine process failures: pending.

## Windows: Companion Mode (`spike-companion probe`)

| Process | Private WS MB | WS MB |
| --- | --- | --- |
| reader (spike-companion) | pending | pending |
| AppleMusic.exe and its helpers | pending | pending |

Also recorded: how often the session sends timeline updates, and how far the position extrapolated between updates drifts.

## Windows: native UI (`spike-ui`, 20,000 songs, 500 albums, 32 MB artwork budget)

Private WS in MB, plus FPS / jank % at the display's refresh rate.

| Variant | Startup | Songs scroll | Albums scroll | Minimized | Tray A (hidden) | Tray B (destroyed) | Recreated |
| --- | --- | --- | --- | --- | --- | --- | --- |
| software, system allocator | pending | pending | pending | pending | pending | pending | pending |
| femtovg (OpenGL), system | pending | pending | pending | pending | pending | pending | pending |
| software, mimalloc | pending | pending | pending | pending | pending | pending | pending |
| femtovg, mimalloc | pending | pending | pending | pending | pending | pending | pending |
| software, system, rows in a Vec | pending | pending | pending | pending | pending | pending | pending |

## Windows: API client (`spike-api`)

| Checkpoint | Private WS MB | Commit MB |
| --- | --- | --- |
| process start | pending | pending |
| after the first requests (TLS, HTTP/2) | pending | pending |
| after the catalog checks | pending | pending |
| after library paging | pending | pending |

## Linux test harness (NOT Windows numbers)

These runs prove that the measurement code works and show trends between variants. The result files are in `spike/results/linux-harness/`. They come from the cloud container that built the spike:

- Ubuntu 24.04 with glibc malloc, in a virtual X display (Xvfb at 60 Hz).
- No GPU. The femtovg renderer ran on Mesa llvmpipe, which does OpenGL on the CPU.
- Memory figures use `RssAnon` from `/proc/<pid>/status` (resident anonymous memory) as the stand-in for private WS.

They say nothing reliable about Windows memory. Do not compare them with the budget.

### Native UI (`spike-ui`, 20,000 songs, 500 albums, 32 MB artwork budget)

Private MB, then FPS / jank % while scrolling. Final binary, one run per variant, 2026-12-10.

| Phase | software, SQLite rows | software, rows in a Vec | femtovg on llvmpipe, SQLite rows |
| --- | --- | --- | --- |
| before the window, library loaded | 5.2 | 10.7 | 5.2 |
| startup | 8.2 | 13.7 | 66.9 |
| songs: steady scroll 2,000 px/s | 8.2 · 61.5 fps · 0.4 % | 13.8 · 62.2 fps · 0.0 % | 68.6 · 62.2 fps · 0.0 % |
| songs: fling 20,000 px/s | 8.7 · 62.1 fps · 0.4 % | 14.1 · 62.2 fps · 0.0 % | 68.6 · 62.1 fps · 0.2 % |
| songs: 50 random jumps, jump→frame p95 | 8.7 · 8.2 ms | 14.1 · 6.5 ms | 68.1 · 17.5 ms |
| albums: first pass 1,500 px/s | 38.9 · 62.2 fps · 0.0 % | 44.3 · 62.3 fps · 0.0 % | 103.5 · 62.2 fps · 0.1 % |
| albums: second pass | 39.6 · 62.2 fps · 0.1 % | 45.3 · 62.2 fps · 0.1 % | 104.3 · 62.2 fps · 0.0 % |
| albums: 30 random jumps, jump→frame p95 | 40.5 · 3.6 ms | 45.4 · 3.1 ms | 104.4 · 14.2 ms |
| minimized (nothing released) | 40.5 | 45.4 | 104.4 |
| tray A: window hidden, caches dropped | 16.7 | 37.4 | 75.6 |
| tray B: window destroyed, caches dropped | 16.7 | 37.4 | 75.5 |
| window recreated, albums scrolled once | 39.0 · 62.3 fps · 0.0 % | 44.5 · 62.2 fps · 0.3 % | 116.4 · 61.4 fps · 0.3 % |
| first frame of the recreated window | 7.0 ms | 8.9 ms | 161.8 ms |
| process start → first frame | 952 ms | 42 ms | 1,055 ms |

How to read the table:

- **Startup time.** "Process start → first frame" in the SQLite columns includes building the synthetic 20,000-song database (729 ms and 436 ms in these two runs). The real app opens an existing file instead, so this is not a startup figure for Tempo.
- **Tray numbers are noisy on Linux.** glibc returns freed heap pages to the OS unpredictably. Four runs of the same scenario (software, SQLite) gave 36, 14, 19 and 17 MB for tray A. Only the Windows run can say how much the tray release really saves.
- **The femtovg column is llvmpipe, not a GPU driver.** llvmpipe keeps its render buffers in ordinary process memory. A real GPU driver on Windows accounts for memory differently. The Windows run decides between software and femtovg.
- **Smoothness was only measured at 60 Hz.** Every variant held the 60 Hz display rate (61–62 fps by the probe) with at most 0.4 % janky frames. High-refresh behaviour needs your monitor.

### Other figures from the same runs (6 SQLite runs, 8 artwork runs)

| Measurement | Result |
| --- | --- |
| SQLite: 128-row page by position (`view_order` table) | p50 84–139 µs |
| SQLite: same page by `LIMIT/OFFSET` | p50 216–374 µs, 2.4–2.8× slower |
| SQLite: FTS5 prefix query | p50 31–51 µs |
| SQLite: file size for 20,000 songs with FTS5 | 5.2 MB |
| Artwork LRU (32 MB budget) | peak 31.9 MB in all 8 runs, never above budget; the final scenario decoded 1,814 tiles and evicted 1,160 |
| Artwork tile generation (160 px, worker thread) | p50 392–473 µs per tile |

### Engine page (`spike/engine/page`, headless Chromium, no DRM)

`test/page-logic.cjs` runs the real `engine.js` in Playwright's Chromium with a stub MusicKit. Result: 20 of 20 checks passed.

- `engine.js` is 33,913 bytes. Recompiling `src/engine.ts` produces the identical file.
- The analyser FFT feed delivered 61 frames of 64 bins in 2.07 s, about 30 fps as designed.
- A 300 Hz low-pass in the EQ graph cut the 6 kHz share of a test signal from 0.50 to 0.014.
- Plain Chromium offers only ClearKey, so this run says nothing about Widevine or PlayReady.
- The Web Audio checks ran on unprotected audio. Whether the graph still hears DRM-protected audio is the Windows `webaudio` test.

### API client (`spike-api` against the local mock)

Debug build, plain HTTP/1.1 to `api/test/mock_api.py` on localhost, so there was no TLS and no HTTP/2. SChannel and HTTP/2 will add memory on Windows. Two runs gave identical figures.

| Checkpoint | Private MB |
| --- | --- |
| process start | 0.9 |
| after the first requests | 2.8 |
| after the catalog checks | 2.8 |
| after library paging (responses dropped) | 3.2 |
