# WebView2Loader.dll (x64)

Microsoft's redistributable WebView2 loader, from the WebView2 SDK. Apps may ship it.

- Copied unchanged from the `webview2-com-sys` 0.39.1 crate, which bundles the SDK's loader.
- SHA-256: `86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5`
- `tempo.exe` embeds it and unpacks it to `%LOCALAPPDATA%\Tempo\engine\` on first use (see `src/assets.rs`). That keeps Tempo a single file on both the MSVC and the MinGW toolchain.
