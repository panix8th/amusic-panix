# Tempo (working title)

A RAM-light Apple Music player for Windows 10 22H2 and Windows 11, written in Rust. The full brief is in [SPEC.md](SPEC.md).

The planned design, to be confirmed by Phase 0:

- **Native UI in Rust (Slint).** Lists and artwork stay in memory Tempo controls.
- **Built-in Mode.** A hidden WebView2 runs only MusicKit JS and plays AAC 256 kbps.
- **Companion Mode.** The official Apple Music app plays Lossless and Hi-Res Lossless; Tempo reads and controls it. No WebView runs in this mode.

## Status: Phase 0 (capability and memory spike)

The spike code is in `spike/` and is throwaway: it exists to measure. No product code has been written yet.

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
