# UI spike (Slint): winit-software, vec model, system allocator

- Measured: 2026-12-10T16:40:44Z on Ubuntu 24.04.5 LTS (Linux 6.18.44-fc-v1478) - NOT a Windows measurement
- Renderer: SLINT_BACKEND=winit-software (graphics API: -; rendering notifier: false), scale factor 1.0, display 60.0 Hz
- Library: 20000 songs (vec model), 500 albums; artwork tiles 160 px (100 KB decoded each), LRU budget 32 MB
- Memory before the window: 0.6 MB at start, 10.7 MB with the library loaded (private WS); process start to first frame 42 ms
- Artwork cache: peak 31.9 MB, 1814 tiles decoded, 1160 evictions; generation p50 413.25 µs per tile (worker thread)

| Phase | FPS | Frame p50 ms | p95 | p99 | Jank % | Jump→frame p95 ms | First frame ms | Page queries | Art cache MB | Private WS MB | Commit MB | WS MB |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| startup: song table at the top | - | - | - | - | - | - | 14.5 | 0 | 2.3 | 13.7 | - | 31.1 |
| songs: steady scroll 2,000 px/s | 62.2 | 16.05 | 16.39 | 17.17 | 0.0 | - | - | 0 | 2.3 | 13.8 | - | 31.2 |
| songs: fling 20,000 px/s | 62.2 | 16.05 | 16.85 | 19.75 | 0.0 | - | - | 0 | 2.3 | 14.1 | - | 31.5 |
| songs: 50 random jumps | - | - | - | - | - | 6.45 | - | 0 | 2.3 | 14.1 | - | 31.5 |
| albums: first pass 1,500 px/s | 62.3 | 16.05 | 16.59 | 16.85 | 0.0 | - | - | 0 | 31.9 | 44.3 | - | 61.7 |
| albums: second pass 1,500 px/s | 62.2 | 16.05 | 16.66 | 17.28 | 0.1 | - | - | 0 | 31.9 | 45.3 | - | 62.7 |
| albums: 30 random jumps | - | - | - | - | - | 3.08 | - | 0 | 31.9 | 45.4 | - | 62.8 |
| minimized (nothing released) | - | - | - | - | - | - | - | 0 | 31.9 | 45.4 | - | 62.8 |
| tray A: window hidden, caches dropped | - | - | - | - | - | - | - | 0 | 0.0 | 37.4 | - | 54.8 |
| tray B: window destroyed, caches dropped | - | - | - | - | - | - | - | 0 | 0.0 | 37.4 | - | 50.9 |
| window recreated, albums scrolled once | 62.2 | 16.05 | 16.61 | 17.16 | 0.3 | - | 8.9 | 0 | 31.9 | 44.5 | - | 61.8 |

Jank = frame interval above 1.5x the display's frame budget, only while content moves every frame. Frame times come from Slint's rendering notifier (GPU renderers) or a per-frame binding probe (software renderer, approximate: it fires when the frame starts). Private WS = Task Manager's "Memory" column; Commit = private bytes.
