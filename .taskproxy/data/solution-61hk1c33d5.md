---
id: "61hk1c33d5"
type: "solution"
name: "Audio output through WASAPI and AudioQueue"
tags:
  - "status:in-review"
  - "problem:fabric-media-s-windows-and-macos-code-has-never-run"
order: "sk"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-09T23:11:16Z"
---

## Summary

`fabric_audio` plays through WASAPI on Windows and Core Audio's AudioQueue on macOS.

## Testing

`fabric_audio` plays through WASAPI on Windows and Core Audio's AudioQueue on macOS: both compile (checked from Linux with `cargo clippy -p fabric_audio --target x86_64-pc-windows-msvc` and `--target aarch64-apple-darwin`), but haven't played sound yet. On each, run the crate's tests, and play a file to hear it:

```pwsh
cargo test -p fabric_audio
cargo run --example play -- FabricFlac/tests/fixtures/stereo16_lpc.flac
```
