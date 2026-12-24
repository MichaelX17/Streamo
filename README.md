<p align="center">
  <img src="resources/logo.png" width="128" height="128" alt="Streamo icon">
</p>

<h1 align="center">Streamo</h1>

<p align="center">
  <b>Go live everywhere at once. Cross-platform, native, and light on your system.</b><br>
  A lightweight live streaming and recording studio written in Rust — based on <a href="https://github.com/midudev/midulive">Midulive</a> by <a href="https://github.com/midudev">midudev</a>.
</p>

<p align="center">
  <a href="https://github.com/MichaelX17/Streamo/releases/latest"><b>Download Latest Release</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md">Build from source</a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="Streamo with a horizontal and a vertical canvas, streaming to YouTube, Twitch, Kick and TikTok">
</p>

## Features

- **Cross-platform**: runs natively on **Linux**, **Windows**, and **macOS** (Apple Silicon).
- **Multistream** to YouTube, Twitch, Kick, Instagram, TikTok, X, Facebook or any RTMP/RTMPS server. Encoded once, sent everywhere; a dropped destination reconnects on its own.
- **Horizontal and vertical at the same time**: a second 9:16 canvas with its own layout for TikTok, Instagram and YouTube Shorts.
- **Twitch and YouTube built in**: sign in and the stream key sets itself. Both chats in one panel, stream title and category without leaving the app, Twitch Enhanced Broadcasting.
- **Sources**: screen, window, camera, mic, images, video, text, countdowns, web pages and on-screen chat.
- **Camera background removal** without a green screen (ONNX Runtime on Linux/Windows, Neural Engine on macOS).
- **Recording** to MP4 straight from the stream, no second encode.
- **Built for long streams**: adaptive bitrate when your upload struggles, and cameras, mics and captures that recover by themselves.
- **Updates itself**: when a new version is out, an **Update** button shows up in the title bar. One click downloads and installs it, showing what's new since the version you had. Never in the middle of a stream.
- **OS secret storage**: stream keys and OAuth tokens are stored in your system's native secret store (Keychain, libsecret, or Windows Credential Manager).
- In **English and Spanish**.

## Light by design

GPU-accelerated compositing (`wgpu` on Linux/Windows, `Metal` on macOS) and hardware video encoding (VA-API / NVENC / QSV / Media Foundation / VideoToolbox) keep CPU and memory usage low. When nothing on screen changes, nothing is redrawn. No Electron, no Chromium.

## Install

Download the latest package for your OS from [Releases](https://github.com/MichaelX17/Streamo/releases/latest):

- **Linux (x86_64)**: download `Streamo-…-linux-x86_64.AppImage`, make it executable (`chmod +x`), and run it.
- **Windows (x64)**: run `Streamo-…-windows-x64-setup.exe` (or use the portable `.zip`).
- **macOS (Apple Silicon, macOS 14+)**: open `Streamo-…-macos-arm64.dmg` and drag **Streamo** to Applications.

## Build from source

```sh
cargo run --release
```

Signing in to Twitch or YouTube needs your own app credentials in `.env.local`: see [Development](docs/DEVELOPMENT.md#platform-credentials).

## Thanks

- To **midudev** and **[Midulive](https://github.com/midudev/midulive)**, which Streamo is based on.
- To **[OBS Studio](https://obsproject.com)** and everyone who has built it over the years. For more than a decade they have made live streaming free and open for everyone, and their work is the bar every streaming app is measured against.

## License

Streamo is free software under the [GNU GPL v3](LICENSE), with the [additional terms](NOTICE.md) inherited from Midulive:

- **Credit**: *"Based on Midulive by midudev"*.
- **Name and icon**: forks need their own name and icon.

Third-party notices are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Platform logos are trademarks of their owners.
