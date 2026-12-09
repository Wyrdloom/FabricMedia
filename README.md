# Fabric Media

Audio and video made in-house for Fabric apps (Task Proxy, Faryn), with no outside crates: WAV, FLAC, Vorbis, MP3 and Opus decoders, VP8, VP9 and AV1 video decoders with playback,
the Ogg, MP4/MOV and Matroska/WebM containers, and audio output with a player so far, each a crate of its own behind a feature of `fabric_media`. H.264, HEVC and AAC are decoded by the
computer's own decoders (`fabric_system_codecs`: FFmpeg's libavcodec loaded at run time on Linux, Media Foundation on Windows, VideoToolbox and AudioToolbox on macOS), never one of Fabric Media's.

Fabric Media's docs live in [Task Proxy](https://www.taskproxy.com), as pages in this repository's `.taskproxy/` folder:
[Fabric Media](.taskproxy/pages/46f82082-2a27-4dad-9d65-5cb8e80a385f.md) and
[Publish](.taskproxy/pages/5c145a3c-728d-4876-890d-978090b7072b.md) (its crates go to crates.io; `PowerShell/Publish.ps1` runs before each commit). Planned work is kept as Task Proxy items in `.taskproxy/data/`, shown on its Tasks screen.

Every crate's own tests need nothing installed (the computer's decoders and sound devices are stand-ins in them), and `cargo test` runs only those. The end-to-end tests in `e2e/` (the `fabric_media_e2e` crate, never published) check the same against this computer's own decoders and sound devices and fail where they're missing; they run on a developer's computer (`PowerShell/Publish.ps1` runs them, or `cargo test -p fabric_media_e2e`), never in CI.

Licensed under the MIT license or the Apache License 2.0, at your option.
