# UI spike (Slint): winit-femtovg, sqlite model, system allocator

- Measured: 2026-12-10T16:42:09Z on Ubuntu 24.04.5 LTS (Linux 6.18.44-fc-v1478) - NOT a Windows measurement
- Renderer: SLINT_BACKEND=winit-femtovg (graphics API: "OpenGL"; rendering notifier: true), scale factor 1.0, display 60.0 Hz
- Library: 20000 songs (sqlite model), 500 albums; artwork tiles 160 px (100 KB decoded each), LRU budget 32 MB
- Memory before the window: 0.6 MB at start, 5.2 MB with the library loaded (private WS); process start to first frame 1055 ms
- SQLite: build 436 ms, file 5.2 MB; 128-row page by position p50 93.05 µs (by OFFSET p50 257.55 µs); FTS5 prefix query p50 41.05 µs
- Artwork cache: peak 31.9 MB, 1814 tiles decoded, 1160 evictions; generation p50 473.25 µs per tile (worker thread)

| Phase | FPS | Frame p50 ms | p95 | p99 | Jank % | Jump→frame p95 ms | First frame ms | Page queries | Art cache MB | Private WS MB | Commit MB | WS MB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| startup: song table at the top | - | - | - | - | - | - | 580.3 | 0 | 2.3 | 66.9 | - | 150.8 |
| songs: steady scroll 2,000 px/s | 62.2 | 16.06 | 16.41 | 17.09 | 0.0 | - | - | 4 | 2.3 | 68.6 | - | 152.4 |
| songs: fling 20,000 px/s | 62.1 | 16.05 | 16.89 | 20.72 | 0.2 | - | - | 40 | 2.3 | 68.6 | - | 152.4 |
| songs: 50 random jumps | - | - | - | - | - | 17.54 | - | 57 | 2.3 | 68.1 | - | 152.0 |
| albums: first pass 1,500 px/s | 62.2 | 16.06 | 16.59 | 17.73 | 0.1 | - | - | 2 | 31.9 | 103.5 | - | 187.4 |
| albums: second pass 1,500 px/s | 62.2 | 16.06 | 16.58 | 16.92 | 0.0 | - | - | 0 | 31.9 | 104.3 | - | 188.2 |
| albums: 30 random jumps | - | - | - | - | - | 14.22 | - | 0 | 31.9 | 104.4 | - | 188.3 |
| minimized (nothing released) | - | - | - | - | - | - | - | 0 | 31.9 | 104.4 | - | 188.3 |
| tray A: window hidden, caches dropped | - | - | - | - | - | - | - | 0 | 0.0 | 75.6 | - | 159.5 |
| tray B: window destroyed, caches dropped | - | - | - | - | - | - | - | 0 | 0.0 | 75.5 | - | 159.5 |
| window recreated, albums scrolled once | 61.4 | 16.06 | 16.58 | 17.57 | 0.3 | - | 161.8 | 1 | 31.9 | 116.4 | - | 200.4 |

Jank = frame interval above 1.5x the display's frame budget, only while content moves every frame. Frame times come from Slint's rendering notifier (GPU renderers) or a per-frame binding probe (software renderer, approximate: it fires when the frame starts). Private WS = Task Manager's "Memory" column; Commit = private bytes.
