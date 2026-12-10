# Decisions

Newest first within each section. "Proposed" means it waits for your answer or for the Windows Phase 0 numbers.

## Open questions for you

1. **Run Phase 0 on Windows.** Run `spike\tools\run-phase0.ps1` (see SETUP.md) and commit `spike/results/*.json|md`, or send them back. Every Windows number in PERF.md, and most of CAPABILITIES.md, waits for this.

The other questions (dependencies, token signing, Credential Manager, artwork decoding, gzip, origin claim) were yours to answer. On 2026-12-10 you asked me to choose; the answers are under [Dependencies](#dependencies).

## Dependencies

Each crate count below comes from `cargo tree` for `x86_64-pc-windows-msvc`, measured against the spike's dependency graph (317 crates, most of them from Slint). Any further crate the spec doesn't list is still raised first.

- **2026-12: The extra crates the spike uses are accepted.**
  - `windows`, `windows-core` 0.62: Win32/WinRT bindings. `webview2-com` depends on them anyway.
  - `windows-future` 0.3: the WinRT async types.
  - `serde_json`: engine IPC, API responses and result files.
  - `slint-build`: compiles `.slint` files at build time.
  - Dev tools only: TypeScript (`tsc`, builds the engine page; `engine.js` is committed) and Python 3 (the API mock).
- **2026-12: `tempo tokengen` signs with Windows CNG through the `windows` crate. 0 new crates.**
  - `CryptDecodeObjectEx` parses the PKCS#8 `.p8`.
  - `BCryptImportKeyPair` + `BCryptSignHash` produce the 64-byte `r‖s` signature that an ES256 JWT uses as is.
  - `BCryptVerifySignature` checks the signature before the token is written.
  - All of these exist in windows 0.62, with the `Win32_Security_Cryptography` feature (type-checked).
  - Rejected: RustCrypto `p256` (+33 crates) and `ring` (+3 crates, with C and assembly in the build).
  - Testing: the JWT assembly (header, claims, base64url) is portable and unit-tested everywhere; the signing call is tested on Windows. `new-dev-token.ps1` stays as the fallback.
- **2026-12: Credential Manager is reached through direct `CredWriteW` / `CredReadW` / `CredDeleteW` calls, not the `keyring` crate.** keyring 4.2 with only its Windows store would add 8 crates, `regex` among them, to wrap the 40 lines the spike already has.
- **2026-12: Artwork is decoded with the `image` crate (JPEG through zune-jpeg), on the same version as Slint's. 0 new crates.**
  - Slint's winit backend always turns on its image decoders, so `image` 0.25 with JPEG and PNG is already compiled into every Slint app on Windows. This corrects an earlier note here that said Slint's image loading was off.
  - It is portable, tested on Linux too, and needs no COM apartment on the decoding thread.
  - Rejected: WIC. It adds no crates either, but brings COM to every decoding thread and Windows-only code for work the bundled decoder already does. WIC's one advantage, scaling while decoding, is not needed: Apple's `{w}x{h}` template delivers the exact size.
- **2026-12: reqwest's `gzip` feature is on. +3 small crates:** `async-compression`, `compression-codecs`, `compression-core`. `flate2` is already in the graph through Slint's PNG support.
  - Why: the first sync of a 20,000-song library is the largest download Tempo makes, and JSON compresses well. Decompression keeps no memory once a response is read.
  - The Phase 0 API step measures the real saving. If Apple's API turns out not to compress, the feature goes.
- **2026-12: The developer token has no `origin` claim by default.** Apple calls the claim optional for web clients. A token made with `-Origin https://engine.tempo.example` is only the retry if sign-in fails (CAPABILITIES.md, Risks).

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
- **2026-12: A prebuilt Phase 0 package, cross-compiled with MinGW-w64 (GNU toolchain).** You asked for an exe, and the build machine has no MSVC.
  - `spike/tools/package-phase0.sh` builds it. The zip holds the five exes, the engine page, `WebView2Loader.dll` and both PowerShell scripts.
  - `run-phase0.ps1` uses `bin\` when it exists and then needs no Rust.
  - Effect on the numbers: the tools' own memory can differ a little from an MSVC build (another C runtime, and WebView2Loader.dll is loaded as a DLL instead of linked in statically). The WebView2 processes and the Apple Music app are unaffected.
  - Every result file records `toolchain`. The product is still built with MSVC.
  - Verified here: every exe imports only Windows system DLLs (plus WebView2Loader.dll for the engine). Not verified: running them. Wine 9.0 aborts at startup in this container, so the first real run is yours.
- **2026-12: The Linux harness numbers are never mixed with Windows numbers.** Every result file names its OS, and every non-Windows file says "NOT a Windows measurement".
- **Open:** the spec's premise "Cider 3 is Rust plus WebView2" was not measured. A fair comparison would measure Cider on the same PC with the same spike tooling. That step is optional and not in `run-phase0.ps1`.
