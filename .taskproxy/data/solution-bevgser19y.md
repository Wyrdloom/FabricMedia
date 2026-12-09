---
id: "bevgser19y"
type: "solution"
name: "H.264, HEVC and AAC through Media Foundation and VideoToolbox"
tags:
  - "status:in-review"
  - "problem:fabric-media-s-windows-and-macos-code-has-never-run"
order: "wt"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-09T23:11:16Z"
---

## Summary

`fabric_system_codecs` decodes and encodes them with Media Foundation on Windows, and VideoToolbox and AudioToolbox on macOS.

## Testing

`fabric_system_codecs` decodes them with Media Foundation on Windows and VideoToolbox and AudioToolbox on macOS: both compile (checked from Linux with `cargo clippy -p fabric_system_codecs --all-targets --target x86_64-pc-windows-msvc` and `--target aarch64-apple-darwin`), but haven't decoded anything yet. Their encoders (`encode`, for Fabric Recorder's recordings without ffmpeg: H.264 and AAC by Media Foundation's encoders, or VideoToolbox and AudioToolbox) compile the same way but haven't encoded anything yet either. Linux's, FFmpeg's libavcodec, is tested, decoding and encoding (VAAPI). On each, run the crate's unit tests, which check each system's code against stand-ins for its decoders written in Rust (written on Linux, so only compiled there, never run), and the end-to-end tests, which decode the fixtures with the computer's own decoders and compare them with ffmpeg's decode, and encode a short video and sound and decode them back (`e2e/tests/encode.rs`: it prints which encoder it used) (HEVC on Windows needs Microsoft's HEVC Video Extensions):

```pwsh
cargo test -p fabric_system_codecs
cargo test -p fabric_media_e2e
```
