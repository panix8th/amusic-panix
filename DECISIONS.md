# Decisions

Newest first within each section. "Proposed" means it waits for your answer or for the Windows Phase 0 numbers.

## Open questions for you

1. **Run Phase 0 on Windows.** Run `spike\tools\run-phase0.ps1` (see SETUP.md) and commit `spike/results/*.json|md`, or send them back. Every Windows number in PERF.md, and most of CAPABILITIES.md, waits for this.
2. **Dependencies the spec doesn't name.** The spec says to ask first. The spike already uses these, because the listed crates need them:

   | Crate / tool | Why | Size / risk |
   | --- | --- | --- |
   | `windows`, `windows-core` 0.62 | Win32/WinRT bindings: process memory, Credential Manager, SMTC, UI Automation, registry. `webview2-com` itself depends on them. | Microsoft-maintained; already in the graph through webview2-com and Slint |
   | `windows-future` 0.3 | WinRT async types (`IAsyncOperation`) live there since windows 0.62 | Already in the graph through `windows` |
   | `serde_json` | JSON for the engine IPC protocol, API responses and result files | Standard |
   | `slint-build` | Compiles `.slint` files at build time | Build-time only; part of Slint |
   | TypeScript (`tsc`, dev tool) | Compiles the engine page to one `engine.js`; the spec says "plain TypeScript" | Dev-time only; `engine.js` is committed |
   | Python 3 (dev tool, optional) | `spike/api/test/mock_api.py`, a local stand-in for the API in tests | Dev-time only, standard library |

   Please confirm these, and answer the product-time questions below.
3. **`tempo tokengen` signing (milestone 2).** The ES256 JWT needs ECDSA P-256 + SHA-256 in Rust. **Proposed:** (a), since it adds no new crates, keeping the PowerShell script as a fallback.

   | Option | How | Crates |
   | --- | --- | --- |
   | (a) | Windows CNG through the `windows` crate (`BCryptImportKeyPair` / `BCryptSignHash`) | None new |
   | (b) | RustCrypto `p256` + `ecdsa` + `sha2` (+ `pkcs8`) | About 10 small crates |
   | (c) | Keep the PowerShell script only | None, but no `tempo tokengen` subcommand |

4. **Credential Manager.** The spec lists the `keyring` crate. The spike calls `CredWriteW`/`CredReadW` directly through `windows`, about 40 lines. On Windows, `keyring` is a wrapper around the same calls. **Proposed:** keep the direct calls and drop `keyring`. Say if you prefer `keyring`.
5. **Compressed API responses.** Without reqwest's `gzip` feature, every response arrives uncompressed. `spike-api` measures the saving for a 100-song library page. The feature pulls in `flate2` (plus `miniz_oxide`). This only matters for the initial library sync. **Proposed:** decide after the Windows numbers.
6. **Artwork decoding (milestone 3).** Real thumbnails need a JPEG decoder. **Proposed:** WIC (Windows Imaging Component) through the `windows` crate. It adds no crates and can scale while decoding (JPEG DCT scaling), so a 160 px tile never decodes the 3000 px original. The alternative is the `image` crate (with `zune-jpeg`): portable, but larger. Slint's own image loading is off, because the workspace disables Slint's default features.
7. **Developer token `origin` claim.** Apple calls it optional for web clients. The default token has none. See CAPABILITIES.md, Risks, for when to try one.

## Architecture

- **2026-12 (proposed): native UI (Slint) + hidden WebView2 engine, not Tauri.**
  - Structural reason: the "Companion Mode, no WebView processes" budget is impossible when the UI is a WebView.
  - Final confirmation needs, from the Windows run: smooth scrolling (`spike-ui`), sign-in and hidden playback (`signin`, `soak`).
- **2026-12: Companion Mode publishes no SMTC session of its own.** The official app already publishes one, and a second entry would duplicate it in the media flyout. Tempo reads and controls the app's session. Tempo's own session (from Rust) exists only in Built-in Mode, and only if `spike-engine smtc` shows that WebView2's own session can be suppressed (`--disable-features=HardwareMediaKeyHandling`).
- **2026-12: The engine page is served from `https://engine.tempo.example` via `SetVirtualHostNameToFolderMapping`.**
  - `.example` is reserved (RFC 2606), so it never reaches the internet, and it gives MusicKit a secure https origin.
  - The page sets a `strict-origin` referrer. An empty referrer breaks `authorize()` ([forum 837028](https://developer.apple.com/forums/thread/837028)).
- **2026-12: The engine is created lazily and destroyed in Companion Mode** (spec). Spike measurement: the `play` scenario measures idle and playing separately, so the cost of keeping an idle engine is known.
- **2026-12: Web Audio is attached lazily and stays for the page's lifetime.**
  - `createMediaElementSource` can be called only once per media element, and routing can't be undone.
  - So the graph is created the first time EQ or the visualizer is turned on. "EQ off" is a flat bypass inside the graph.
  - Fully releasing it means reloading the engine page. That's acceptable, since the engine already restores queue and position after a crash.
- **2026-12: All Apple Music API calls are made from Rust** (reqwest, native TLS = SChannel). The WebView only plays.

## UI

- **2026-12: Slint, Royalty-free licence 2.0** (desktop apps allowed with attribution, [LICENSE.md](https://github.com/slint-ui/slint/blob/master/LICENSE.md)). iced stays the fallback only if Slint blocks something essential.
- **2026-12: Lists are SQLite-paged models.**
  - The song table reads 128-row pages by position from a materialised sort order (`view_order(pos, song_id)`), with an 8-page LRU.
  - Linux harness: a page read by position is 2.4 to 2.8x faster than `LIMIT/OFFSET` (p50 84–139 µs vs 216–374 µs over six runs), and FTS5 prefix search on 20,000 songs answers in 31–51 µs.
  - Holding the same 20,000 rows as one in-memory `Vec` model cost +5.5 MB.
- **2026-12: The album grid is a ListView of rows of tiles.** Slint has no virtualized grid widget. A row model gives the same virtualization, and the column count follows the window width.
- **2026-12: Artwork tiles are decoded at the exact physical size** (logical size x scale factor, updated when the window moves to a monitor with another DPI). They live in a byte-budget LRU (default 32 MB, as in the spec).
- **2026-12: On minimize to tray, drop the caches and force the list rows to re-sync.**
  - Why: a hidden Slint window never renders, so rows already on screen could keep their images alive until the next frame. After clearing, the spike reads the lists' geometry, which makes Slint re-sync the rows with the models at once.
  - The Linux runs can't show whether this helps: glibc kept freed heap pages differently each time (tray memory 36, 14, 19 and 17 MB in four runs of the same scenario). The Windows runs decide.
  - The harness also measures destroying the whole window for the tray and recreating it on restore.
- **Proposed: Slint's `SystemTrayIcon` (feature `system-tray`, Slint 1.19) for the tray,** instead of a tray crate. To evaluate in milestone 2.
- **Pending (Phase 0 numbers):** software renderer vs femtovg (OpenGL), and system allocator vs mimalloc. On Linux, femtovg ran on Mesa's software OpenGL and cost 60 to 80 MB more than the software renderer. That says nothing about a Windows GPU driver, which is exactly what `spike-ui` measures there.

## Engine

- **Pending (Phase 0 numbers):** which browser arguments to keep. Rule (spec): only arguments that lower memory beyond run-to-run noise and keep DRM playback working. `--disable-component-update` is excluded up front: the Widevine CDM arrives through the component updater.
- **Pending:** whether to set MemoryUsageTargetLevel=Low while playing hidden. `play` measures it, and `soak` checks that playback stays reliable with it.

## Tokens and secrets

- **2026-12: The developer token is created locally** by `spike/tools/new-dev-token.ps1` (ES256 over `{iss, iat, exp}` with header `{alg, kid}`; optional `origin`).
  - It is valid for 180 days by default, and at most 182 (Apple's limit is 15,777,000 s). The spikes warn 14 days before expiry.
  - It is stored at `%APPDATA%\TempoSpike\developer-token.jwt`, outside the repository.
  - No `aud`/`sub` claims: they belong to App Store Connect tokens, not to Apple's MusicKit developer token format.
- **2026-12: The Music User Token lives in Windows Credential Manager** (`TempoSpike/MusicUserToken` for the spike). It is redacted in every log and result file.
- **2026-12: Phase 0 results are shareable by design.**
  - Your library, device names, now-playing details and the Apple Music UI tree go to `spike/results/private/` (git-ignored).
  - Public result files hold only counts, timings and memory.

## Measurement

- **2026-12: "Memory" = private working set** (Task Manager's "Memory" column), from `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize` ([docs](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex2)).
  - On builds without it, the spikes count non-shareable pages with `QueryWorkingSet` and record which method was used.
  - Working set and commit (private bytes) are recorded too. Engine memory sums every WebView2 process.
- **2026-12: The Linux harness numbers are never mixed with Windows numbers.** Every result file names its OS, and every non-Windows file says "NOT a Windows measurement".
- **Open:** the spec's premise "Cider 3 is Rust plus WebView2" was not measured. A fair comparison would measure Cider on the same PC with the same spike tooling. That step is optional and not in `run-phase0.ps1`.
