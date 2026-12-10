# UI spike (Slint): winit-software, sqlite model, system allocator

- Measured: 2026-12-10T16:39:18Z on Ubuntu 24.04.5 LTS (Linux 6.18.44-fc-v1478) - NOT a Windows measurement
- Renderer: SLINT_BACKEND=winit-software (graphics API: -; rendering notifier: false), scale factor 1.0, display 60.0 Hz
- Library: 20000 songs (sqlite model), 500 albums; artwork tiles 160 px (100 KB decoded each), LRU budget 32 MB
- Memory before the window: 0.6 MB at start, 5.2 MB with the library loaded (private WS); process start to first frame 952 ms
- SQLite: build 729 ms, file 5.2 MB; 128-row page by position p50 138.55 µs (by OFFSET p50 373.75 µs); FTS5 prefix query p50 51.1 µs
- Artwork cache: peak 31.9 MB, 1814 tiles decoded, 1160 evictions; generation p50 416.5 µs per tile (worker thread)

| Phase | FPS | Frame p50 ms | p95 | p99 | Jank % | Jump→frame p95 ms | First frame ms | Page queries | Art cache MB | Private WS MB | Commit MB | WS MB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| startup: song table at the top | - | - | - | - | - | - | 68.0 | 0 | 2.3 | 8.2 | - | 27.0 |
| songs: steady scroll 2,000 px/s | 61.5 | 16.06 | 17.1 | 19.56 | 0.4 | - | - | 4 | 2.3 | 8.2 | - | 27.0 |
| songs: fling 20,000 px/s | 62.1 | 16.04 | 17.23 | 20.09 | 0.4 | - | - | 40 | 2.3 | 8.7 | - | 27.5 |
| songs: 50 random jumps | - | - | - | - | - | 8.21 | - | 57 | 2.3 | 8.7 | - | 27.5 |
| albums: first pass 1,500 px/s | 62.2 | 16.05 | 16.66 | 17.66 | 0.0 | - | - | 2 | 31.9 | 38.9 | - | 57.7 |
| albums: second pass 1,500 px/s | 62.2 | 16.06 | 16.64 | 17.92 | 0.1 | - | - | 0 | 31.9 | 39.6 | - | 58.4 |
| albums: 30 random jumps | - | - | - | - | - | 3.64 | - | 0 | 31.9 | 40.5 | - | 59.3 |
| minimized (nothing released) | - | - | - | - | - | - | - | 0 | 31.9 | 40.5 | - | 59.3 |
| tray A: window hidden, caches dropped | - | - | - | - | - | - | - | 0 | 0.0 | 16.7 | - | 35.5 |
| tray B: window destroyed, caches dropped | - | - | - | - | - | - | - | 0 | 0.0 | 16.7 | - | 31.6 |
| window recreated, albums scrolled once | 62.3 | 16.05 | 16.69 | 17.94 | 0.0 | - | 7.0 | 1 | 31.9 | 39.0 | - | 57.8 |

Jank = frame interval above 1.5x the display's frame budget, only while content moves every frame. Frame times come from Slint's rendering notifier (GPU renderers) or a per-frame binding probe (software renderer, approximate: it fires when the frame starts). Private WS = Task Manager's "Memory" column; Commit = private bytes.
