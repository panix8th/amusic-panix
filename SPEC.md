# Build "Tempo": a RAM-light Apple Music player for Windows, written in Rust

Working title, rename freely. Paste this whole file into Claude Code (or save it as SPEC.md in an empty repo and tell Claude Code: "Read SPEC.md and start with Phase 0").

## Mission

Build a Windows desktop Apple Music client that beats Cider on three things at once:

- **RAM**: the lowest memory footprint of any Apple Music client on Windows. This is the top engineering priority after correctness.
- **Features**: everything Cider does, plus more (see the feature spec).
- **Audio quality**: the best quality that is legitimately possible on Windows, including a way to listen in Lossless and Hi-Res Lossless.

Platform: Windows 10 22H2 and Windows 11, x64 (ARM64 later if cheap). This is a personal app for me, not a store product.

## Read this first: the constraints that shape everything

- **DRM decides the architecture.** On Windows, the only way a third-party app can play Apple Music is Apple's web player library, MusicKit JS, running inside a browser engine with EME/DRM support. A pure native Rust app cannot play Apple Music by itself.
- **WebView2 is the browser engine.** It ships with Windows, is Chromium-based, and supports Widevine out of the box. Do not use Electron (plain Electron has no Widevine; the castLabs fork is heavy and adds signing hassle).
- **MusicKit JS is capped at 256 kbps AAC.** Apple does not support Lossless or Hi-Res through MusicKit JS, and lossless streams are FairPlay-protected. No third-party Windows app can play lossless itself without breaking DRM, and we will never do that.
- **The legitimate lossless route is the official Apple Music app for Windows**, which supports Lossless (up to 24-bit/48 kHz) and Hi-Res Lossless (up to 24-bit/192 kHz). So Tempo gets a second playback mode, Companion Mode, where the official app does the playing and Tempo is the UI, brain and integrations around it (details below).
- **Cider 3 is already Rust plus WebView2.** "Written in Rust" alone will not beat it on RAM. The wins must come from architecture: a native Rust UI, a hidden and minimal WebView2 used only as an audio engine, aggressive memory discipline, and a Companion Mode that needs no WebView at all.

## Target architecture (validate in Phase 0)

```
+-----------------------------------------------+
| tempo.exe (Rust, native UI)                   |
|  UI: Slint (GPU-rendered, virtualized lists)  |
|  Core: tokio, reqwest, rusqlite (FTS5)        |
|  Apple Music API client (dev + user token)    |
|  Artwork cache, lyrics, scrobbling, stats     |
|  Windows: SMTC, tray, hotkeys, taskbar, toast |
|  Optional: local API server, Discord IPC      |
+-------------------+---------------------------+
                    | IPC (postMessage / JSON)
     +--------------+---------------+
     |                              |
+----v---------------------+   +----v-------------------------+
| Built-in Engine          |   | Companion Mode               |
| Hidden WebView2          |   | Official Apple Music app     |
| Tiny local engine page   |   | plays (Lossless / Hi-Res)    |
| MusicKit JS v3 only      |   | Tempo reads + controls it    |
| Web Audio EQ, analyser   |   | via SMTC, UIA fallback       |
| AAC 256 kbps             |   | No WebView running at all    |
+--------------------------+   +------------------------------+
```

Key decisions:

- **Native UI in Rust, not a web UI.** Most of a music app's memory is artwork and huge lists. Keep both in Rust where we control every byte. Default toolkit: Slint (declarative, GPU-rendered, virtualized ListView, low memory). Only switch to iced if Slint blocks something essential, and justify it in DECISIONS.md. Confirm Slint's license fits a personal app.
- **WebView2 only as an invisible audio engine.** Create it with webview2-com (or wry only if it exposes everything below), hidden, with its own user data folder, loading a tiny local engine page (served via virtual host mapping so it has an https origin) that contains MusicKit JS and nothing else. Never load the full music.apple.com web app. The engine is created lazily on first Built-in playback and destroyed when idle in Companion Mode.
- **All Apple Music API calls happen in Rust** (reqwest with developer token and Music-User-Token headers), not in the WebView. The WebView only plays audio.
- **Fallback architecture** (only if Phase 0 proves the above unworkable): Tauri 2 with a lean SolidJS or Svelte UI and MusicKit JS in the same WebView. Document why if you fall back.

## Hard rules

- **Public APIs only**: MusicKit JS and the documented Apple Music API. No private or undocumented Apple endpoints, no scraping, no tokens lifted from the Apple Music website.
- **Never decrypt, record, capture to disk, or re-encode protected audio.** Never work around FairPlay, Widevine or PlayReady. Visualizer and EQ work happens in memory on the live stream only, and raw audio never leaves the engine.
- **Never show a quality label that is not true.** Built-in Mode shows "AAC 256 kbps". Companion Mode shows only what can be verified (for example "Playing in Apple Music app"), never a guessed bit depth.
- **No fake features**: no visualizer driven by random data, no EQ sliders that do nothing.
- **Every feature that costs memory or CPU is lazy**: off until used, released when no longer needed.
- **Ask me before adding any dependency that is not listed in this spec.** Prefer few, small crates.
- **Keep CAPABILITIES.md, DECISIONS.md and PERF.md up to date** in the repo at all times.

## Tech stack

- Rust stable, edition 2024, MSVC toolchain. Workspace with crates:
  - `tempo-app` (binary, Slint UI, wiring)
  - `tempo-core` (state, queue model, settings, event bus)
  - `tempo-api` (Apple Music API client, token handling, paging, rate limit handling)
  - `tempo-engine` (hidden WebView2 host, engine page, IPC protocol)
  - `tempo-companion` (SMTC session reader and controller, UI Automation fallback)
  - `tempo-store` (rusqlite with FTS5: library index, history, lyrics cache, smart playlist rules)
  - `tempo-media` (artwork fetching, downsampling, disk cache, in-memory LRU with a byte budget)
  - `tempo-integrations` (Windows SMTC for our own session, tray, hotkeys, taskbar buttons, toasts, Discord IPC, Last.fm, ListenBrainz, local API server)
- Engine page: plain TypeScript compiled to one small JS file, no framework.
- Secrets: Windows Credential Manager (keyring crate) for the Music User Token and Last.fm session. Developer token config is never committed.
- Release profile: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`. Measure system allocator vs mimalloc and keep whichever gives the lower working set.

## Tokens

- **Developer token**: a JWT (ES256) signed with my MusicKit private key (.p8), key ID and team ID. Add a `tempo tokengen` subcommand that creates it locally. Max lifetime is 6 months; the app warns me two weeks before expiry. Never commit the .p8 or tokens.
- **Music User Token**: obtained once through MusicKit JS `authorize()` in the engine (handle the Apple sign-in popup via WebView2 new-window events), sent to Rust over IPC, stored in Credential Manager, reused by both modes.

## Phase 0: capability and memory spike (do this first, then STOP)

Build throwaway prototypes and measure everything. For memory, report private working set and working set per process, including every WebView2 child process (use the WebView2 environment's process info API plus Windows process memory APIs). Build a `--mem-report` dev flag for this.

- **Engine**: hidden WebView2 plus the minimal engine page with MusicKit JS v3. Verify: sign-in works, a catalog song plays, which key system is used (query EME for Widevine and PlayReady), playback continues reliably while the WebView is hidden and the main window is minimized to tray for 60+ minutes.
- **Engine memory experiments**: measure idle, playing, playing hidden, and playing with MemoryUsageTargetLevel set to Low. Try browser arguments one at a time (for example disabling GPU for the engine, since it renders nothing, and disabling unneeded features) and keep only those that lower memory without breaking DRM playback.
- **Web Audio**: can MusicKit's audio element be routed through a Web Audio graph (BiquadFilter EQ plus AnalyserNode) with audible processed output and non-zero analyser data? If DRM blocks it, EQ and visualizer are dropped from Built-in Mode and logged.
- **Output device**: does setSinkId on the audio element work in WebView2, so the user can choose the output device inside Tempo?
- **SMTC**: does WebView2 publish its own media session to Windows from MusicKit's navigator.mediaSession? Decide whether to use it or publish our own session from Rust, with no duplicate entries in the Windows media flyout.
- **Companion Mode**: with the official Apple Music app playing, read its session via GlobalSystemMediaTransportControlsSessionManager: title, artist, album, artwork thumbnail, timeline, playback state, and which controls work (play, pause, next, previous, seek, shuffle, repeat). Compare with a UI Automation reader as fallback. Test whether music.apple.com links or any URL scheme open a specific album or song in the official app.
- **Native UI**: Slint prototype with a virtualized 20,000-row song table and a 500-album artwork grid. Measure RAM and scrolling smoothness at high refresh rate.
- **API from Rust**: library paging (songs, albums, playlists), catalog search, recommendations, charts, stations, ratings, add to library, playlist edits, and whether audio variant info (Lossless, Hi-Res, Atmos badges) is available.

Deliver CAPABILITIES.md (what works, what does not, with evidence) and PERF.md (a table of memory per process per scenario). Recommend: native UI plus hidden engine, or the Tauri fallback, based on measured numbers. Then stop and wait for my go-ahead.

## Memory budget (initial targets, revise after Phase 0 with real numbers)

| Scenario | Target |
| --- | --- |
| Companion Mode, window open, browsing | tempo.exe under 80 MB, no WebView processes |
| Companion Mode, minimized to tray | tempo.exe under 40 MB |
| Built-in Mode, minimized to tray, playing | tempo.exe under 40 MB, engine as low as WebView2 allows (measured, then budgeted) |
| Built-in Mode, window open, 20k-song library | tempo.exe under 120 MB including artwork cache |

Memory techniques to apply everywhere:

- **Artwork**: request Apple artwork at the exact pixel size needed (the API uses size templates), decode in Rust, keep thumbnails as compressed files on disk, and keep decoded images only in a byte-budgeted LRU (default 32 MB, configurable). Evict on minimize.
- **Blurred backgrounds**: pre-render a tiny blurred image in Rust and scale it up. Never blur live.
- **Lists**: virtualized rows only. Library data lives in SQLite, not in big in-memory vectors. Query pages on scroll.
- **Minimize to tray**: drop decoded images, shrink caches, set the engine's memory target to Low, pause all non-essential timers and polling.
- **No background polling while hidden** except what playback, scrobbling and the release radar strictly need. Release radar refreshes at most every few hours.
- **Integrations** (local API server, Discord, web remote) start only when enabled.

## Feature spec

### 1. Playback modes and audio quality

- **Built-in Mode**: MusicKit JS engine, AAC 256 kbps, full control, EQ and visualizer if Phase 0 allows.
- **Companion Mode (Lossless)**: the official Apple Music app plays (Lossless and Hi-Res per its own settings); Tempo shows Now Playing, lyrics, stats, Discord, scrobbling, overlay, mini player and transport controls. Where deep links work, browsing in Tempo can open albums and songs in the official app.
- One-click mode switch in the player and in settings, with a short honest explanation of the trade-off.
- Quality chip in the player showing only verified facts, plus an info sheet explaining the signal path (mode, codec where known, output device, note that Bluetooth cannot carry lossless).
- Built-in Mode extras (only if Phase 0 confirms): 10-band parametric EQ with presets and preamp, per-output-device EQ profiles, volume normalization, output device picker.

### 2. Library

- Songs, albums, artists, playlists, music videos, genres, recently added.
- Song table with resizable, reorderable, hideable columns and multi-key sorting. Column browser (genre / artist / album). Adjustable album grid.
- Instant local search over the library via SQLite FTS5.
- Artist pages: discography, singles, appears on, similar artists.
- Add to library, add to playlist, create and rename playlists. If the API cannot delete library items or remove playlist tracks (verify), show a clear message, never fail silently.
- Smart playlists: local rule engine (genre, year, date added, play count from Tempo's own history, loved, duration, artist, audio variant such as "Hi-Res available"). Option to snapshot one into a real Apple Music playlist.

### 3. Discovery

- Home: recommendations, recently played, heavy rotation, made-for-you mixes, charts (country switchable), curated playlists, radio stations.
- Browse by genre, mood and decade.
- Start a station from any song, album or artist. Autoplay similar music when the queue ends (toggle).
- Release radar: new releases from artists in my library, built locally.

### 4. Search and command palette

- Unified catalog plus library search, instant, keyboard navigable, grouped results.
- Command palette (Ctrl+K): search plus actions ("play next", "go to artist", "toggle shuffle", "add to playlist X", "switch to Companion Mode").
- Recent searches.

### 5. Queue and playback controls

- Queue panel: up next, history, drag to reorder, play next, play later, remove, clear, shuffle remaining, save as playlist. Queue persists across restarts.
- Shuffle, repeat one and all, sleep timer (duration, end of track, end of album), seek bar with hover preview.
- Debounced, crash-proof rapid skipping.

### 6. Now Playing

- Full-window immersive player: large artwork, pre-blurred artwork background, colors from artwork.
- Synced lyrics from LRCLIB: line highlight, smooth auto-scroll, click a line to seek, word-by-word when enhanced LRC exists, per-track offset that is saved, plain lyrics fallback, SQLite cache.
- Visualizer (Built-in Mode only, only if Phase 0 confirms Web Audio access): FFT data from the engine's AnalyserNode sent to Rust at a capped rate, drawn natively. Off by default.
- Info panel: editorial notes, release date, label, credits where available.

### 7. Windows integration

- Our own SMTC session: Windows media flyout, media keys, lock screen.
- Tray icon with mini controls, close-to-tray, start with Windows (optional).
- Mini player: small always-on-top window.
- Taskbar thumbnail buttons (previous, play/pause, next) and jump list (recent playlists).
- Configurable global hotkeys.
- Optional toast notification on track change.
- Windows 11 Mica or Acrylic backdrop if the UI toolkit supports it cheaply.

### 8. Integrations

- Last.fm scrobbling (now playing, standard scrobble rules, offline queue, love sync).
- ListenBrainz scrobbling.
- Discord Rich Presence via local IPC: track, artist, artwork, elapsed time, hide when paused, privacy toggle.
- Local Now Playing API (off by default): localhost or LAN, token protected, HTTP plus WebSocket, exposing track, progress, artwork URL and mode. Ship a CSS-customizable browser-source overlay page for streaming software.
- Web remote: control Tempo from a phone browser on the same network, paired by QR code.

All integrations work in both Built-in and Companion Mode.

### 9. Stats and history

- Tempo's own listening history in SQLite (both modes).
- Stats: top artists, albums and tracks by week, month, year and all time; listening time; genres; hour-of-day heatmap; share of listening in Companion (Lossless) vs Built-in.
- Export as CSV and JSON.

### 10. Design and customization

- Premium, modern Windows look. Dark, light, auto. Accent color fixed or taken from current artwork. Compact or comfortable density.
- Theme files (colors, radii, fonts) with import and export.
- Keyboard first: every action has a shortcut, cheat sheet on Ctrl+/.
- Accessibility: screen reader labels, keyboard focus, high contrast, reduced motion.
- Localization ready, shipping English and German.

### 11. Robustness

- Clear states for: no subscription, signed out, expired developer token, offline, content unavailable in region, official Apple Music app not installed or not running (Companion Mode).
- Engine crash recovery: if the WebView2 engine process dies, restart it and restore queue and position.
- Structured logging (tracing) with a log viewer in a debug menu.
- Tests: unit tests for API client (recorded fixtures), queue model, smart playlist rules, lyrics parser, scrobble rules; integration tests for the engine IPC protocol.

## Milestones

1. Phase 0 spike, CAPABILITIES.md, PERF.md, architecture recommendation (stop for review)
2. Workspace skeleton, token tooling, sign-in, engine host, basic player, tray, SMTC
3. Library index, search, command palette, artwork pipeline with memory budget
4. Queue, Now Playing, lyrics
5. Companion Mode
6. Discovery, stations, release radar, smart playlists
7. EQ, output device picker, visualizer (as far as Phase 0 allowed)
8. Integrations: Last.fm, ListenBrainz, Discord, local API, overlay, web remote
9. Stats, themes, accessibility, localization, mini player, taskbar and hotkeys
10. Memory and performance pass against the budget, then an installer (MSI or NSIS)

For every milestone: short plan first, implement, cargo clippy clean, tests passing, re-run the PERF.md scenarios and record the numbers, update DECISIONS.md, give me a summary of what works and what does not, commit with conventional commit messages. A milestone is not done if it breaks the memory budget without a written reason.

## Before writing any code

Tell me exactly what I need to set up manually, at minimum: Apple Developer Program membership, a MusicKit identifier and private key (.p8) with key ID and team ID, a Last.fm API key, the official Apple Music app from the Microsoft Store (for Companion Mode), and the Rust plus MSVC build tools. Then start Phase 0.
