# Capabilities (Phase 0)

What works, what does not, and the evidence. Status values:

| Status | Meaning |
| --- | --- |
| **pending** | Built and type-checked for `x86_64-pc-windows-msvc`, not yet run on Windows. Comes from `spike\tools\run-phase0.ps1`. |
| **verified here** | Ran in this repository's Linux test harness (headless Chromium, Xvfb, a mock API). This proves the measuring code works, not the Windows behaviour. |
| **documented** | Apple's or Microsoft's documentation or staff answers say so. Not measured by us. |
| **not possible** | Ruled out by DRM, by the platform, or by the hard rules. |

> No Windows PC was attached to the session that built the spike, so no Windows result exists yet. Every Windows row stays **pending** until the results of `run-phase0.ps1` are committed. Nothing here is estimated.

## Phase 0 questions

### Built-in engine (hidden WebView2 + MusicKit JS v3)

| Question (SPEC) | Measured by | Status | Notes |
| --- | --- | --- | --- |
| Sign-in works (`authorize()`, Apple popup via WebView2 NewWindowRequested) | `spike-engine signin` | pending | Biggest risk, see [Risks](#risks). The engine page sends a `strict-origin` referrer, because an empty referrer is a known cause of `AUTHORIZATION_ERROR` ([forum 837028](https://developer.apple.com/forums/thread/837028)). The token goes to Credential Manager, never to a file. |
| A catalog song plays | `spike-engine play` | pending | Plays the public #1 chart song (`results/sample-ids.json`, from the API step). Records the bitrate MusicKit reports, so the "AAC 256 kbps" label is checked, not assumed. |
| Which key system is used (Widevine / PlayReady) | `spike-engine probe` | pending; probe logic verified here | `requestMediaKeySystemAccess` for 7 key systems: Widevine, three PlayReady names, FairPlay, ClearKey. For Widevine and PlayReady it tries each robustness level (software and hardware) and 7 audio codecs (AAC, HE-AAC, ALAC, FLAC, E-AC-3, AC-3, Opus). It also hooks MusicKit's own EME calls, so it records which key system MusicKit actually asks for and gets. In plain headless Chromium only ClearKey is granted (no CDM), as expected. `--key-system widevine/playready` forces one. |
| Playback survives 60+ min hidden, window minimized to tray | `spike-engine soak --minutes 65` | pending | Every minute it records position, state and engine memory. It flags stalls (position not moving while "playing"), unexpected pauses and engine process failures. After the first minute the engine runs with MemoryUsageTargetLevel=Low, so most of the hour runs the way Tempo would in the tray. Prefers a station (endless queue), else repeat-all. |
| Engine memory: idle, playing, hidden, MemoryUsageTargetLevel=Low | `spike-engine play` | pending | Median of several samples per state, for every WebView2 process (process info API + process tree) and the host. |
| Browser arguments, one at a time | `spike-engine memexp` | pending | 13 experiments, for example `--disable-gpu`, `--in-process-gpu`, out-of-process audio off, `--renderer-process-limit=1`, low-end device mode. A baseline runs first and last to measure noise. An argument counts only if it saves more than the noise (at least 2 MB) **and** DRM playback still works. The winners are then measured combined. `--disable-component-update` is marked risky: the Widevine CDM arrives through the component updater. |
| Web Audio: EQ + analyser on MusicKit's audio element | `spike-engine webaudio` | pending; graph logic verified here | Two checks are verified here. A control tone through the same graph gives non-zero analyser data. A 300 Hz low-pass cuts the high-frequency energy share from 0.50 to 0.014, so the EQ really acts on the signal (an objective check, not a listening test). On Windows the spike adds the DRM-protected stream and an A/B question: "do you hear the low-pass?". If the analyser reads zero on protected audio, EQ and visualizer are dropped from Built-in Mode, as the spec requires. |
| Output device choice (`setSinkId`) | `spike-engine sink` | pending; detection verified here | `setSinkId` on the element, and on the AudioContext when Web Audio is attached. Device labels need a media permission. The spike grants it for the test, then resets it, and prints labels only to the console. |
| Does WebView2 publish its own media session (SMTC)? Can ours replace it without duplicates? | `spike-engine smtc` | pending | It runs twice: as-is, and with `--disable-features=HardwareMediaKeyHandling` plus our own session published from Rust (`ISystemMediaTransportControlsInterop`). It counts the entries in the Windows media flyout and tests the media keys. |

### Companion Mode (official Apple Music app)

| Question (SPEC) | Measured by | Status | Notes |
| --- | --- | --- | --- |
| Read title, artist, album, artwork thumbnail, timeline, playback state | `spike-companion probe` | pending | Uses GlobalSystemMediaTransportControlsSessionManager. It watches update events for 60 s: how often the timeline updates, and how far the extrapolated position drifts from the truth. Track details and the thumbnail go to `results/private` only. |
| Which controls work: play, pause, next, previous, seek, shuffle, repeat | `spike-companion controls` | pending | Tries each control, checks the effect by reading the session back, then restores the state. Seek is also confirmed by asking you. |
| UI Automation as a fallback | `spike-companion uia` | pending | Dumps the app's automation tree (privately) and lists the transport buttons, sliders, and any text with quality keywords. It also checks whether the tree contains the now-playing text. |
| Do music.apple.com links or URL schemes open a specific album or song in the app? | `spike-companion links` | pending | Reads the URL schemes and web-link hosts from the app's package manifest. Then opens the album and song with each, and you confirm what opened. |
| Quality shown in Companion Mode | — | rule | Only verified facts, for example "Playing in Apple Music app". The spike looks for quality text in the app's UI tree; if it finds none, Tempo shows no bit depth. |

### Native UI (Slint)

| Question (SPEC) | Measured by | Status | Notes |
| --- | --- | --- | --- |
| 20,000-row virtualized song table | `spike-ui` | verified here (Linux, 60 Hz); Windows pending | Rows come from SQLite pages of 128 rows (an 8-page LRU), never from one big vector. It scrolls at 2,000 and 20,000 px/s and does random jumps. Linux, software renderer: 61–62 fps at 60 Hz, at most 0.4 % janky frames, a random jump is on screen within 8.2 ms (p95). See PERF.md. |
| 500-album artwork grid | `spike-ui` | verified here; Windows pending | Tiles are rendered at the exact physical pixel size on a worker thread, into a byte-budget LRU (32 MB). Minimize to tray drops all decoded images. |
| Smooth at high refresh rate | `spike-ui` (software and femtovg renderers, system and mimalloc allocators) | pending | Jank = a frame interval over 1.5x the display's frame time. This needs your real display: Xvfb only runs at 60 Hz. |
| Slint licence fits a personal app | — | documented | Royalty-free licence 2.0: desktop apps allowed, with attribution ([LICENSE.md](https://github.com/slint-ui/slint/blob/master/LICENSE.md)). |

### Apple Music API from Rust

`spike-api` makes every call from Rust with reqwest (native TLS = SChannel on Windows). The WebView makes no API calls. The client logic is verified here against a local mock (`spike/api/test/mock_api.py`):

- paging with `next` links and `meta.total`;
- HTTP 429 with `Retry-After`;
- writes that restore what they changed;
- no tokens sent to the artwork CDN;
- library ids and library search terms removed from the public log.

The real API results are pending.

| Feature (SPEC) | Endpoint (documented) | Status |
| --- | --- | --- |
| Library paging: songs, albums, playlists, artists, music videos | `GET /v1/me/library/{type}?limit=100` + `next` | pending. Records ms per page, `meta.total`, the share of each attribute (for example whether songs carry `dateAdded`), and the share with a catalog id |
| Catalog search, hints, suggestions | `/v1/catalog/{sf}/search`, `/search/hints`, `/search/suggestions` | pending |
| Library search | `/v1/me/library/search` | pending (Tempo will search its own SQLite FTS5 index; this is the fallback) |
| Recommendations, recently played, heavy rotation, recently added | `/v1/me/recommendations`, `/v1/me/recent/played[/tracks]`, `/v1/me/history/heavy-rotation`, `/v1/me/library/recently-added` | pending |
| Charts, country switchable | `/v1/catalog/{sf}/charts` in two storefronts | pending |
| Genres, charts per genre | `/v1/catalog/{sf}/genres`, `charts?genre=` | pending. No documented "browse by mood" endpoint was found; mood and decade browsing will need search or curated playlists |
| Stations: song, artist, live radio, personal | `songs/{id}/station`, `artists/{id}/station`, `stations?filter[featured]=apple-music-live-radio`, `stations?filter[identity]=personal` | pending. Albums have no station relationship: Tempo starts the station of the album's first song or of its artist |
| Artist pages: discography, singles, appears on, similar | `artists/{id}/view/{full-albums, singles, appears-on-albums, similar-artists, top-songs, latest-release, ...}` | pending |
| Lossless / Hi-Res / Atmos badges | `extend=audioVariants` on albums; `audioTraits` on songs | pending. Measured as badge coverage over the top-10 chart albums. These are catalog metadata only. |
| Ratings: read, love / unlove | `GET/PUT/DELETE /v1/me/ratings/songs/{id}` | pending (`--write-tests`, restores the original rating) |
| Add to library | `POST /v1/me/library?ids[songs]=` | pending (re-adds a song that is already in the library, so nothing changes) |
| Create playlist, add tracks | `POST /v1/me/library/playlists`, `POST .../playlists/{id}/tracks` | pending (creates "Tempo Phase 0 test (safe to delete)") |
| Rename playlist, remove tracks, delete playlist, remove from library | none | **not possible** with documented endpoints. Apple staff have said the API only adds to the library and to editable playlists ([forum 107807](https://developer.apple.com/forums/thread/107807), [683035](https://developer.apple.com/forums/thread/683035), [707759](https://developer.apple.com/forums/thread/707759)). Tempo will show a clear message and offer to open the item in Apple Music. The spike does not call undocumented endpoints. |
| Map "title + artist" (all Companion Mode sees) to a catalog id | catalog search; `songs?filter[isrc]=` | pending. Measured as the share of chart songs whose top search hit is the right song. Needed for artwork at our size, lyrics lookup and stats in Companion Mode. |
| Artwork at exact sizes | `{w}x{h}` URL template | pending. Fetches 160, 320 and 600 px and checks the JPEG dimensions and byte sizes. |
| Compressed responses | `Accept-Encoding: gzip` | pending. Measures bytes on the wire for 100 library songs. Decoding gzip would need reqwest's `gzip` feature: a dependency question in DECISIONS.md. |

### Tokens

| Item | Status | Evidence |
| --- | --- | --- |
| Developer token (ES256 JWT) from the .p8, Key ID, Team ID | verified here | `spike/tools/new-dev-token.ps1` ran in PowerShell 7.4 with a throwaway P-256 key. OpenSSL verified the signature independently. The lifetime (182 days) stays under Apple's 15,777,000 s limit, and the Rust parser accepts the token (days left, origin claim). The same code path runs in Windows PowerShell 5.1 (`ECDsa.Create(ECParameters)`), but 5.1 itself is not tested here. |
| Expiry warning 14 days ahead | verified here (unit tests) | `spike-common` token tests |
| Music User Token in Credential Manager | pending | Written by `spike-engine signin` (target `TempoSpike/MusicUserToken`), read by the API step. |

## Not possible (by design)

- **Lossless or Hi-Res through MusicKit JS.** It plays AAC 256 kbps; lossless streams are FairPlay-protected. Built-in Mode will show "AAC 256 kbps" and nothing else.
- **Recording, capturing or re-encoding protected audio.** The engine keeps analyser levels and FFT magnitudes in memory only.
- **Undocumented Apple endpoints** (delete, rename, Apple lyrics) and tokens taken from the Apple Music website.
- **A bit-exact or exclusive-mode path in Companion Mode.** The official app plays through the Windows mixer (shared mode), so Windows converts to the device format set in Sound settings. To be confirmed by `spike-companion uia`/`probe`; Tempo will not claim more than it can verify.

## Risks

1. **MusicKit v3 sign-in in WebView2.** In October 2026 developers reported that `authorize()` fails with `AUTHORIZATION_ERROR` after "Allow" in regular Chrome and Edge on Windows. Apple DTS called it "open and under investigation" ([forum 853567](https://developer.apple.com/forums/thread/853567)). Another report (also unresolved) says the error happens with and without an `origin` claim ([forum 837028](https://developer.apple.com/forums/thread/837028)).
   - Apple calls the origin claim "optional, but recommended for web clients". The spike's default token has none.
   - If `signin` fails, retry once with a token made with `-Origin https://engine.tempo.example`. The API step then sends the matching `Origin` header automatically.
   - If sign-in fails both ways, Built-in Mode is blocked until Apple fixes it, and so are the `/v1/me` endpoints. Companion Mode (no Music User Token needed for playback) and catalog browsing still work.
2. **Hardware DRM.** PlayReady hardware security in Edge/WebView2 depends on the GPU and driver ([Chromium issue 406357270](https://issues.chromium.org/issues/406357270)). `probe` records which key system MusicKit actually uses. `memexp` checks that `--disable-gpu` does not break playback before recommending it.
3. **Hidden-window throttling.** Chromium may throttle hidden pages. The soak test is the evidence. If hidden playback stalls, one mitigation to test is a controller that stays "visible" but is zero-sized or off-screen.
4. **No Windows numbers yet.** The architecture recommendation below rests on structure, not on measured memory.

## Recommendation (provisional, until the Windows results are in)

Build the **native UI (Slint) plus a hidden WebView2 engine**, as the spec proposes. Don't use the Tauri fallback.

- **Structural reason.** The spec's budget includes "Companion Mode, window open: tempo.exe under 80 MB, **no WebView processes**". A Tauri UI *is* a WebView, so that budget is impossible with it by construction. Its floor is also the WebView2 idle footprint that `spike-engine probe` measures, before any UI content.
- **Linux harness reason.** The Slint prototype holds 20,000 songs (SQLite-paged) at 8 MB private memory with the software renderer. The artwork LRU dominates and is bounded by its budget.
- **What would overturn it:**
  - Slint scrolls poorly at your refresh rate with both renderers (`spike-ui`).
  - Something essential can't be done natively.
  - A hidden WebView2 can't keep playing (`soak`), which would hurt both architectures equally.
