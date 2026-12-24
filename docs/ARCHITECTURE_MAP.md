# Architecture Map

Static map of `midulive` (v0.4.0, Rust 2024, macOS 14+ arm64) + `web/` site. Keep ≤200 lines; no code snippets >5 lines.

## Module Map
- **`src/main.rs`** — App bootstrap, GPUI lifecycle, top-level wiring.
- **`src/config.rs`** — Persistent JSON schema (`Config`, scenes, sources, destinations, accounts, UI settings) + atomic 0600 save/load.
- **`src/engine/`** — Media pipeline:
  - `core.rs`, `core/enhanced_session.rs`, `enhanced.rs`: session orchestration & enhanced broadcasting.
  - `capture.rs`, `devices.rs`, `browser.rs`, `media.rs`, `voice.rs`: video/screen/audio/WKWebView inputs.
  - `compositor.rs`, `compositor/{chat_feed,twitch_alerts}.rs`, `gpu.rs`: Metal frame compositing & overlays.
  - `video_encoder.rs`, `audio.rs`, `flv.rs`, `rtmp.rs`, `output.rs`, `recorder.rs`, `recorder/index.rs`, `segment.rs`: encoding, RTMP(S) streaming, MP4/FLV recording.
  - `sys.rs`: system metrics & OS helpers.
- **`src/ui/`** — GPUI desktop interface (`main_view.rs`, `live_panel.rs`, `settings.rs`, `chat.rs`, `chat/twitch_alerts.rs`, `dialogs.rs`, `meters.rs`, `gpu.rs`, `twitch.rs`, `youtube.rs`, `history.rs`, `update.rs`, `about.rs`, `clipboard.rs`, `measured.rs`, `ui_tests/`, `mouse_tests.rs`).
- **`src/twitch/`** — Twitch API, IRC/EventSub chat, commands, HTTP client.
- **`src/youtube/`** — YouTube API, live chat, OAuth PKCE (`pkce.rs`), emoji table (`emojis.rs`).
- **`src/` misc** — `i18n.rs`, `logging.rs`, `obs_import.rs`, `selftest.rs`, `update.rs`.
- **`crates/obs-compat/`** (`streamo-obs-compat`) — Out-of-process `libobs` plugin host (`--obs-host` self-spawn via `streamo`, plus standalone `streamo-obs-host` bin for dev/tests) with `dlopen`/`LoadLibraryExA` loader, SHM video transport, and virtual audio/video sources.
- **`crates/platform/`** (`midulive-platform`) — 19 unsafe FFI modules wrapping Apple frameworks (`aac`, `av`, `capture`, `cf`, `cg`, `ci`, `cm`, `consts`, `cv`, `fs`, `input`, `iokit`, `metal`, `process`, `text`, `vision`, `vt`, `web`).
- **`vendor/`** — Local patches for `gpui-pre` and `gpui-pre-apple` (`=0.3.12`), wired via `[patch.crates-io]`.
- **`resources/`** — `Info.plist`, `entitlements.plist`, `AppIcon.icns`, `en.lproj/` & `es.lproj/` `InfoPlist.strings`, SVG/PNG icons, `youtube-emojis.tsv`.
- **`web/`** — Static `midu.live` site (vanilla HTML/CSS/JS, Geist fonts, images, `_headers`, `cloudflare.config.ts`, `wrangler.jsonc`). No bundler.
- **`scripts/`** — POSIX `sh` build/release tooling (`bundle.sh`, `package.sh`, `release.sh`, `licenses.sh`, `licenses.hbs`) + `make-icon.py` (Python 3 + Pillow).

## Data Flow
1. **Capture:** `crates/platform` (ScreenCaptureKit, AVFoundation, WKWebView, CoreAudio) → `src/engine/{capture,audio,browser}.rs`.
2. **Composite:** `src/engine/{compositor,gpu}.rs` composites sources, effects, countdowns, and chat/alert overlays on Metal (`objc2-metal`).
3. **Preview:** Shared Metal textures feed `src/ui/{gpu,main_view}.rs` (GPUI canvas).
4. **Encode & Output:** `video_encoder.rs` (VideoToolbox) + `audio.rs` (AAC) → `flv.rs`/`rtmp.rs` (RTMP(S) via `rustls`) and/or `recorder.rs` (local MP4/FLV).
5. **Chat & Alerts:** `src/twitch/` and `src/youtube/` poll/stream messages → `src/ui/chat.rs` & `src/engine/compositor/{chat_feed,twitch_alerts}.rs`.

## Persistence (`config.json`)
No SQL/NoSQL database or migrations. All state lives in a single JSON file (`config.json`, 0600 atomic write via `tempfile` + `rustix`):
- Top-level `Config`: `VideoSettings`, `VerticalSettings`, `TransitionSettings`, `OutputSettings`, `AudioSettings`, `UiSettings`.
- `Scene` list → `Source` list (`Layout`, `Crop`, `Effects`, `Countdown`, `BrowserSource`, `ChatFeed`, `ChatHighlight`, `TwitchAlert`).
- `Destination` list (RTMP URLs + stream keys), `MouseBinding` list.
- `TwitchAccount`, `YouTubeClient`, `YouTubeAccount` (OAuth tokens/secrets currently stored in plaintext JSON).

## External Dependencies
- **UI:** `gpui-kit` `0.10.0` + vendored `gpui-pre` / `gpui-pre-apple` `=0.3.12`.
- **Apple FFI:** `objc2` `0.6`, `objc2-{app-kit,core-foundation,core-graphics,core-image,core-media,core-video,foundation,metal}` `0.3`, `dispatch2`.
- **Networking/TLS:** `rustls` `0.23`, `webpki-roots`, `sha2`, `bytes`.
- **Runtime/Utils:** `serde`/`serde_json`, `anyhow`, `crossbeam-channel`, `async-channel`, `parking_lot`, `chrono`, `dirs`, `rustix`, `tempfile`, `log`, `arrayvec`, `getrandom`.

## Build & Release
- **macOS build/test:** `cargo test`, `cargo clippy -p midulive-platform -- -W clippy::undocumented_unsafe_blocks`.
- **Licenses:** `./scripts/licenses.sh` (`cargo-about` + `about.toml` → `THIRD_PARTY_LICENSES.md`).
- **Packaging (single-binary OBS host):** Linux (`scripts/package-linux.sh`), Windows (`scripts/package-windows.ps1` + `resources/windows/streamo.nsi`), and macOS (`scripts/bundle.sh`) all intentionally ship only the `streamo` binary; `obs-compat` self-spawns `streamo --obs-host` for out-of-process plugin isolation.
- **App release:** `./scripts/release.sh <X.Y.Z>` (arm64 build, codesign, `notarytool`, GitHub Release, `midudev/homebrew-tap` cask).
- **Web deploy:** `cf deploy .` or `npx wrangler deploy` inside `web/` (domains: `midu.live`, `www.midu.live`).
