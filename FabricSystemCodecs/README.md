# fabric_system_codecs

Fabric Media's H.264 (AVC), HEVC (H.265) and AAC, decoded by the computer's own decoders rather than one shipped in the crate: their patents' licences cover the systems that come with them. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia), turned on there by the `system-codecs` feature.

- **Linux** (and the other Unixes but macOS): FFmpeg's libavcodec, loaded when first used (`dlopen`, never linked), any version from FFmpeg 4 to 9 (`libavcodec.so.58` to `.63`). Only what's the same in every one of those versions is used. A computer without it is told to install ffmpeg.
- **Windows:** Media Foundation's H.264, HEVC and AAC decoders, their COM interfaces declared in the crate. HEVC needs Microsoft's HEVC Video Extensions where Windows didn't come with it.
- **macOS:** VideoToolbox for video, AudioToolbox's AudioConverter for AAC.

Video frames go in as MP4 and Matroska store them (after their lengths, with the `avcC` or `hvcC` setup) or as Annex B, each with a tag, and pictures come out as RGBA with their frames' tags; AAC packets go in with their AudioSpecificConfig (`aac::adts` reads ADTS streams) and come out as interleaved `f32` samples. The tests decode files made by `tests/fixtures/make.py` with ffmpeg (libx264, libx265 and its own AAC encoder), compared on Linux against ffmpeg's own decode; they need ffmpeg installed.

Licensed under the MIT license or the Apache License 2.0, at your option.
