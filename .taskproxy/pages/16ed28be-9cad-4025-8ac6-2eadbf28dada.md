---
title: "Review"
subtitle: "Finished work waiting to be checked"
---

# Review

<!-- segment -->

Work that's done in the code but still needs checking by hand, on another computer, or a step only Erik can take. Once it's checked, take it off this page; if it isn't right, move it back to the [Tasks](/3c1de7ec-5e67-40de-be53-ae49e36111a1) page with what was found.

<!-- segment -->

## Check audio output on Windows and macOS

`fabric_audio` plays through WASAPI on Windows and Core Audio's AudioQueue on macOS: both compile (checked from Linux with `cargo clippy -p fabric_audio --target x86_64-pc-windows-msvc` and `--target aarch64-apple-darwin`), but haven't played sound yet. On each, run the crate's tests, and play a file to hear it:

```pwsh
cargo test -p fabric_audio
cargo run --example play -- FabricFlac/tests/fixtures/stereo16_lpc.flac
```

<!-- segment -->

## Check H.264, HEVC and AAC on Windows and macOS

`fabric_system_codecs` decodes them with Media Foundation on Windows and VideoToolbox and AudioToolbox on macOS: both compile (checked from Linux with `cargo clippy -p fabric_system_codecs --all-targets --target x86_64-pc-windows-msvc` and `--target aarch64-apple-darwin`), but haven't decoded anything yet. Their encoders (`encode`, for Fabric Recorder's recordings without ffmpeg: H.264 and AAC by Media Foundation's encoders, or VideoToolbox and AudioToolbox) compile the same way but haven't encoded anything yet either. Linux's, FFmpeg's libavcodec, is tested, decoding and encoding (VAAPI). On each, run the crate's unit tests, which check each system's code against stand-ins for its decoders written in Rust (written on Linux, so only compiled there, never run), and the end-to-end tests, which decode the fixtures with the computer's own decoders and compare them with ffmpeg's decode, and encode a short video and sound and decode them back (`e2e/tests/encode.rs`: it prints which encoder it used) (HEVC on Windows needs Microsoft's HEVC Video Extensions):

```pwsh
cargo test -p fabric_system_codecs
cargo test -p fabric_media_e2e
```

