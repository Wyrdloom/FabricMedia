# fabric_system_codecs

Fabric Media's H.264 (AVC), HEVC (H.265) and AAC, decoded by the computer's own decoders rather than one shipped in the crate, and H.264 and AAC encoded by its own encoders: their patents' licences cover the systems that come with them. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia), turned on there by the `system-codecs` feature.

- **Linux** (and the other Unixes but macOS): FFmpeg's libavcodec, loaded when first used (`dlopen`, never linked), any version from FFmpeg 4 to 9 (`libavcodec.so.58` to `.63`). Only what's the same in every one of those versions is used. A computer without it is told to install ffmpeg.
- **Windows:** Media Foundation's H.264, HEVC and AAC decoders, their COM interfaces declared in the crate. HEVC needs Microsoft's HEVC Video Extensions where Windows didn't come with it.
- **macOS:** VideoToolbox for video, AudioToolbox's AudioConverter for AAC.

Video frames go in as MP4 and Matroska store them (after their lengths, with the `avcC` or `hvcC` setup) or as Annex B, each with a tag, and pictures come out as RGBA with their frames' tags; AAC packets go in with their AudioSpecificConfig (`aac::adts` reads ADTS streams) and come out as interleaved `f32` samples.

Encoding (`VideoEncoder`, `encode_aac`) takes NV12 pictures and interleaved `f32` samples and gives H.264 frames as MP4 keeps them, with their `avcC`, and AAC-LC frames with their AudioSpecificConfig. Windows uses Media Foundation's encoders (the GPU's where its driver offers one, else Microsoft's), macOS VideoToolbox and AudioToolbox, and Linux libavcodec's (VAAPI, NVENC, AMF, Quick Sync, x264 or OpenH264, whichever opens first), which needs FFmpeg 9's libavcodec; a computer without an encoder is told what's missing.

The crate's tests are unit tests that need no decoder installed: each system's functions are reached through a table of them (or a trait for the loader), which the tests fill with stand-ins written in Rust (the Windows and macOS encoders' calls aren't reached that way: what they work out without the system is tested apart from them). Fabric Media's end-to-end tests (its `e2e/` crate, run on a developer's computer, never in CI) decode the files `tests/fixtures/make.py` makes with ffmpeg (libx264, libx265 and its own AAC encoder) with the computer's own decoders, compared on Linux against ffmpeg's own decode; they need those decoders, and fail without them.

Licensed under the MIT license or the Apache License 2.0, at your option.
