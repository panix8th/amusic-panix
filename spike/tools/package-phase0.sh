#!/usr/bin/env bash
# Cross-compiles the Phase 0 tools for Windows (x64) on Linux and packs them
# with the runner into a zip that needs neither Rust nor Visual Studio.
#
# Needs (Ubuntu): sudo apt-get install gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64
#                 rustup target add x86_64-pc-windows-gnu
# Usage:          spike/tools/package-phase0.sh [output-dir]   (default: <repo>/dist)
#
# The product will be built with MSVC. This package uses MinGW-w64 (the GNU
# toolchain) because Linux has no MSVC; every result file records which one.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
spike="$(dirname "$here")"
repo="$(dirname "$spike")"
out="${1:-$repo/dist}"
target=x86_64-pc-windows-gnu

cd "$spike"
cargo build --release --target "$target" -p spike-engine -p spike-companion -p spike-api -p spike-ui
cargo build --release --target "$target" -p spike-ui --features mimalloc --target-dir target/mimalloc

rel="target/$target/release"
mrel="target/mimalloc/$target/release"
commit="$(git -C "$repo" rev-parse --short HEAD)"
if ! git -C "$repo" diff --quiet HEAD -- spike; then commit="$commit-dirty"; fi
built="$(date -u +%Y-%m-%dT%H:%MZ)"

stage="$(mktemp -d)"
trap 'rm -rf -- "${stage:?}"' EXIT
pkg="$stage/tempo-phase0"
mkdir -p "$pkg/bin/page" "$pkg/tools"

cp "$rel/spike-engine.exe" "$rel/spike-companion.exe" "$rel/spike-api.exe" "$rel/spike-ui.exe" "$pkg/bin/"
cp "$mrel/spike-ui.exe" "$pkg/bin/spike-ui-mimalloc.exe"
# GNU builds load WebView2Loader.dll at run time (MSVC builds link it
# statically). It is the redistributable loader from Microsoft's WebView2 SDK,
# shipped inside the webview2-com-sys crate.
loader="$(find "$rel/build" -path '*webview2-com-sys-*/out/x64/WebView2Loader.dll' | head -n 1)"
[ -n "$loader" ] || { echo "WebView2Loader.dll not found under $rel/build" >&2; exit 1; }
cp "$loader" "$pkg/bin/"
cp engine/page/engine.html engine/page/engine.js "$pkg/bin/page/"
cp tools/run-phase0.ps1 tools/new-dev-token.ps1 "$pkg/tools/"
cp "$repo/SETUP.md" "$pkg/SETUP.md"
# Double-click entry point. It runs every step, the 65-minute soak test
# included; extra arguments (for example -ApiWriteTests) are passed on.
printf '%s\r\n' \
    '@echo off' \
    'rem Tempo Phase 0: runs every step, including the 65-minute soak test.' \
    'rem Extra arguments are passed on, for example:  "Run Phase 0.cmd" -ApiWriteTests' \
    'powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0tools\run-phase0.ps1" -Soak %*' \
    'echo.' \
    'pause' > "$pkg/Run Phase 0.cmd"

# Windows-only DLLs a MinGW build might pull in by accident must not appear.
for exe in "$pkg"/bin/*.exe; do
    if x86_64-w64-mingw32-objdump -p "$exe" | grep -i -E 'DLL Name: (libgcc|libstdc|libwinpthread)' >&2; then
        echo "$exe depends on a MinGW runtime DLL" >&2
        exit 1
    fi
done

sed 's/$/\r/' > "$pkg/README.txt" <<EOF
Tempo Phase 0 tools for Windows 10 22H2 and Windows 11 (x64)
=============================================================

These are the Phase 0 measurement tools, not the Tempo player. They answer
the Phase 0 questions on your PC: Apple sign-in, DRM, memory per process,
Companion Mode, UI smoothness and the Apple Music API. You need neither
Rust nor Visual Studio.

Built $built from commit $commit of the repository's spike\\ folder.

Before you start (once)
-----------------------
SETUP.md, sections 1 to 5, has the details.

1. Apple Developer Program membership. Then a MusicKit key: the .p8 file,
   its Key ID and your Team ID.
2. Create the developer token. It is signed on this PC; nothing is uploaded.
   In PowerShell, in this folder:

   powershell -ExecutionPolicy Bypass -File tools\\new-dev-token.ps1 -KeyPath C:\\path\\AuthKey_XXXXXXXXXX.p8 -KeyId XXXXXXXXXX -TeamId YYYYYYYYYY

3. An Apple Music subscription. For the Companion Mode step: the Apple Music
   app from the Microsoft Store, signed in, with Lossless on.

Run
---
Double-click "Run Phase 0.cmd". Or, in PowerShell in this folder:

   powershell -ExecutionPolicy Bypass -File tools\\run-phase0.ps1 -Soak

- It takes about 45 minutes, plus 65 for the soak test at the end, which
  needs no input. To skip the soak test, run the PowerShell command
  without -Soak.
- Keep speakers or headphones on: some steps ask what you hear or see.
- Add -ApiWriteTests to also test writes. They love a song and restore its
  rating, re-add a song already in your library, and create a playlist named
  "Tempo Phase 0 test (safe to delete)". Delete that playlist afterwards.
- To run single steps, add -Only to the PowerShell command, for example:
  -Only probe,api

Results
-------
Send back results\\phase0-report.md and the .json files next to it.
Keep results\\private\\ to yourself: it holds your library, device names and
the Apple Music window tree.

If Windows blocks the tools
---------------------------
The exe files are not code-signed.
- Unblock the zip before you extract it: right-click, Properties, Unblock.
  Or in PowerShell: Unblock-File .\\tempo-phase0-$commit.zip
- If SmartScreen appears, choose "More info", then "Run anyway".
- If Smart App Control is on, Windows refuses unsigned programs. Say so and
  we will find another route.

How these were built
--------------------
Cross-compiled on Linux for x86_64-pc-windows-gnu (MinGW-w64): Rust release
build, full LTO. The product will be built with MSVC. Result files record
the toolchain. The tools' own memory may differ slightly between the two
toolchains; WebView2's processes and the Apple Music app are not affected.
WebView2Loader.dll is Microsoft's redistributable WebView2 loader.
SHA256SUMS.txt lists a checksum for every file.
EOF

(cd "$pkg" && find . -type f ! -name SHA256SUMS.txt -print0 | sort -z | xargs -0 sha256sum | sed 's/$/\r/') > "$pkg/SHA256SUMS.txt"

mkdir -p "$out"
zip="$out/tempo-phase0-$commit.zip"
python3 -I - "$stage" "$zip" <<'PY'
import os, sys, zipfile
stage, dest = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for root, _, files in os.walk(stage):
        for name in sorted(files):
            path = os.path.join(root, name)
            z.write(path, os.path.relpath(path, stage))
PY
echo "$zip"
