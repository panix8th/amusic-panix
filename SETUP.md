# Manual setup

Everything you need to set up yourself, in order. Phase 0 needs sections 1 to 5. Section 6 applies only if you build the tools from source instead of using the prebuilt package. Keep every key and token out of the repository. `.gitignore` blocks `*.p8` and `*.jwt`, but don't rely on that alone.

## For Phase 0

### 1. Apple Developer Program membership

- Enroll at <https://developer.apple.com/programs/enroll/>. It costs USD 99 a year (or the local price), and an individual membership is enough.
- Approval can take a day or two.
- A free Apple developer account cannot create MusicKit keys.

### 2. MusicKit identifier, private key (.p8), Key ID and Team ID

On <https://developer.apple.com/account>, under Certificates, Identifiers & Profiles:

1. **Create the identifier.**
   1. Go to Identifiers, click **+**, choose **Media IDs**, then Continue.
   2. Enter the description `Tempo` and an identifier such as `media.com.yourname.tempo`.
   3. Enable **MusicKit**, then Continue and Register.
2. **Create the key.**
   1. Go to Keys and click **+**.
   2. Name the key `Tempo MusicKit`.
   3. Tick **Media Services (MusicKit, ShazamKit, Apple Music Feed)** and click **Configure**.
   4. Pick the Media ID from step 1, then Save, Continue and Register.
3. **Download the key file.** Click **Download** to get `AuthKey_XXXXXXXXXX.p8`. Apple lets you download it **only once**.
   - Store it outside this repository, for example in `%USERPROFILE%\Keys\`.
   - Keep a backup in your password manager.
4. **Note your Key ID and Team ID.**
   - The **Key ID** is the 10 characters shown with the key.
   - The **Team ID** is on the Membership details page (also 10 characters).
5. **Create the developer token.** This signs it locally; nothing is uploaded:

   ```powershell
   cd <repo>\spike
   powershell -ExecutionPolicy Bypass -File tools\new-dev-token.ps1 -KeyPath $env:USERPROFILE\Keys\AuthKey_XXXXXXXXXX.p8 -KeyId XXXXXXXXXX -TeamId YYYYYYYYYY
   ```

   - With the prebuilt package, run the same command in the extracted `tempo-phase0` folder instead of `<repo>\spike`.
   - The token is written to `%APPDATA%\TempoSpike\developer-token.jwt` and is valid for 180 days. Apple allows at most about 6 months.
   - The spikes warn you 14 days before it expires.
   - Run the same command again to renew it.

### 3. An Apple ID with an active Apple Music subscription

- Individual, Family or Student plans all work.
- Use the same Apple ID for the Tempo sign-in test and for the official app.

### 4. The official Apple Music app (Companion Mode)

1. Install **Apple Music** from the Microsoft Store (publisher Apple Inc.) and sign in.
2. Open Settings, then Playback, then Audio Quality. Turn on **Lossless**. Pick Hi-Res Lossless if your DAC can take it.
3. Set the Windows output format. The app plays through the Windows mixer (shared mode), so Windows converts everything to the output device's default format.
   - Open Settings, System, Sound, your output device, then **Output settings, Format**.
   - Choose the highest format your DAC supports, for example 24 bit, 192000 Hz.
   - Bluetooth headphones cannot carry lossless.

### 5. WebView2 Evergreen Runtime

- It is already installed on Windows 11 and on an updated Windows 10. Look for "Microsoft Edge WebView2 Runtime" under Installed apps.
- If it is missing: `winget install Microsoft.EdgeWebView2Runtime`
- Keep Windows updated. The memory counter that matches Task Manager's "Memory" column (private working set) needs Windows 11 or Windows 10 22H2 with updates from September 2023 or later. On older builds the spikes fall back to another counter and say so.

### 6. Rust and the MSVC build tools (and Git): only to build from source

Skip this section if you use the prebuilt package. Otherwise run these in a terminal:

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
winget install Rustlang.Rustup
winget install Git.Git
```

Then open a new terminal and run:

```powershell
rustup default stable-x86_64-pc-windows-msvc
rustup component add clippy rustfmt
```

- The build tools install "Desktop development with C++", which includes MSVC v143 and the Windows SDK.
- You need Rust 1.85 or newer (edition 2024).
- **Optional:** Node.js LTS (`winget install OpenJS.NodeJS.LTS`), only if you want to rebuild the engine page from TypeScript. The compiled `engine.js` is committed.

### Then run Phase 0

**Option A: the prebuilt package.** It needs no Rust and no Visual Studio.

1. Unblock `tempo-phase0-<commit>.zip` (right-click, Properties, Unblock), then extract it.
2. Double-click `Run Phase 0.cmd` in the extracted `tempo-phase0` folder. It runs every step, including the 65-minute soak test at the end. Or, in PowerShell in that folder:

   ```powershell
   powershell -ExecutionPolicy Bypass -File tools\run-phase0.ps1 -Soak
   ```

- The exe files are not code-signed. If SmartScreen appears, choose "More info", then "Run anyway".
- The package is cross-compiled with the GNU toolchain (MinGW-w64), because the machine that builds it has no MSVC. `spike/tools/package-phase0.sh` rebuilds it, and every result file records the toolchain.

**Option B: build from source.** This needs section 6:

```powershell
cd <repo>\spike
powershell -ExecutionPolicy Bypass -File tools\run-phase0.ps1
```

Both routes:

- Plan for about 45 minutes. Keep headphones or speakers on: some checks ask what you hear or see.
- Add `-Soak` for the 65-minute hidden-playback test.
- Add `-ApiWriteTests` to let the API check do the following, then delete that playlist in Apple Music afterwards:
  - love a song and restore its rating;
  - re-add a song already in your library;
  - create a playlist named "Tempo Phase 0 test (safe to delete)".
- Results land in `tempo-phase0\results\` (prebuilt) or `spike\results\` (from source). `phase0-report.md` combines them; send it back together with the `.json` files.
- `results\private\` holds your library, device names and the Apple Music window tree. Git ignores it. Do not share it.

## Later milestones (not needed yet)

| What | Where | Needed for |
| --- | --- | --- |
| Last.fm API key and shared secret | <https://www.last.fm/api/account/create> | Milestone 8: scrobbling, love sync |
| ListenBrainz user token | <https://listenbrainz.org/settings/> | Milestone 8 |
| Discord application ID (Rich Presence) | <https://discord.com/developers/applications>: New Application, copy the Application ID | Milestone 8 |
| Installer tool: WiX Toolset (MSI) or NSIS | decided in milestone 10 | Milestone 10 |
| Code signing certificate | optional for a personal app; without it SmartScreen warns once | Milestone 10 |

Tempo will store the Last.fm session and the Music User Token in Windows Credential Manager. Never paste keys or tokens into a chat, an issue or a commit.
