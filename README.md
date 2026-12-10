# Tempo (working title)

A RAM-light Apple Music player for Windows 10 22H2 and Windows 11, written in Rust. The full brief is in [SPEC.md](SPEC.md).

## Tempo 0.1

One file, `tempo.exe`. No installer, no runtime to install (WebView2 ships with Windows).

- **Apple Music app mode (default, no setup).**
  - The official Apple Music app plays, in Lossless or Hi-Res Lossless as set in that app.
  - Tempo shows what plays, with artwork and synced lyrics (LRCLIB): the line follows the song, and clicking a line jumps there.
  - Tempo controls it: play/pause, next, previous, seek, shuffle, repeat.
  - No WebView runs in this mode.
- **Built-in mode.** Tempo plays by itself through MusicKit JS in a hidden WebView2, AAC 256 kbps.
  - You can search Apple Music and play songs and albums from Tempo.
  - It needs a MusicKit developer token, which Tempo creates in Settings from your `.p8` key, and your Apple ID for full songs.
  - Without signing in, Apple plays 30-second previews.
- **Honest quality label.** "Playing in Apple Music app" or "AAC 256 kbps"; never a guessed bit depth.
- **Memory first.**
  - Slint's software renderer.
  - Artwork decoded once at the size shown, never upscaled.
  - The WebView2 engine starts only when Built-in mode plays, and stops when you switch away.
- **Your files.**
  - Settings and the developer token: `%APPDATA%\Tempo`.
  - Log file and the engine's WebView2 profile: `%LOCALAPPDATA%\Tempo`.
  - The Apple Music sign-in: Windows Credential Manager.

Not in 0.1 yet: library browsing, queue editing, tray icon, mini player, EQ, scrobbling, Discord, stats and themes. The milestones in SPEC.md bring them.

Build it yourself on Windows with `cargo build --release -p tempo-app` (Rust + MSVC). On Linux, cross-compile the same exe with MinGW-w64: `cargo build --release --target x86_64-pc-windows-gnu -p tempo-app`.

| Crate | What it does |
| --- | --- |
| `crates/tempo-app` | the window (Slint), wiring, artwork processing |
| `crates/tempo-core` | settings, paths, log file, LRC lyrics parser |
| `crates/tempo-api` | Apple Music API, developer token (creation with Windows CNG), Credential Manager, LRCLIB |
| `crates/tempo-engine` | Built-in engine: hidden WebView2 with the MusicKit page (embedded in the exe) |
| `crates/tempo-companion` | Apple Music app mode: the app's Windows media session |

## Status: Phase 0 (capability and memory spike)

The spike code is in `spike/` and is throwaway: it exists to measure. The Windows measurements are still to come; Tempo 0.1 was built on the provisional design before them.

| File | What it holds |
| --- | --- |
| [SETUP.md](SETUP.md) | What you set up by hand (Apple developer key, tokens, tools) and how to run Phase 0 |
| [CAPABILITIES.md](CAPABILITIES.md) | What works and what doesn't, with evidence |
| [PERF.md](PERF.md) | Memory per process per scenario, and frame times |
| [DECISIONS.md](DECISIONS.md) | Decisions, and the open questions that need your answer |

The Windows measurements come from `spike\tools\run-phase0.ps1` on your PC (see SETUP.md). You can run it from the prebuilt package, which needs no Rust or Visual Studio, or build the tools from source. Until those results are in, every Windows number in PERF.md reads "pending".

## Spike layout

```
spike/
  common/     memory snapshots (per process, incl. WebView2 children), tokens, result files
  engine/     hidden WebView2 host + engine page (TypeScript -> engine.js, MusicKit JS v3)
  companion/  official Apple Music app: SMTC reader/controller, UI Automation, deep links
  ui/         Slint: 20,000-row song table + 500-album grid, scroll and memory benchmark
  api/        Apple Music API from Rust (reqwest), plus a local mock for tests
  tools/      new-dev-token.ps1 (ES256 developer token), run-phase0.ps1 (runs everything),
              package-phase0.sh (cross-compiles the prebuilt Windows package on Linux)
  results/    measurements (private/ is git-ignored: personal data;
              linux-harness/ holds test runs from Linux, not Windows numbers)
```

Build: `cd spike && cargo build --release`. This needs Windows with the MSVC toolchain. On other systems the workspace still builds, but `spike-engine` and `spike-companion` only print that they need Windows.
