---
id: "ew9nv8nyqh"
type: "solution"
name: "Containers, VP8, VP9 and AV1, and Playback"
tags:
  - "status:in-progress"
  - "problem:fabric-media-can-t-play-video"
order: "ct"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-09T23:11:16Z"
---

## Summary

The containers are done (`fabric_mp4`, `fabric_matroska`: tracks, sample times, sync frames, composition offsets). Fragmented MP4 (`moof`, with `mvex`'s defaults), which streamed and recorded video uses, is read too, tested against ffmpeg's fragmenting of the same files. H.264 and HEVC are decoded by the computer's own decoders (`fabric_system_codecs`), never Fabric Media's (patent-encumbered, as AAC is). VP8, VP9 and AV1 play through `video` from WebM, Matroska, MP4 and IVF. VP8 and playback are done: `fabric_vp8` and `video::Playback`, which gives RGBA frames for any moment, so each app draws them its own way (Task Proxy's Files through Fabric UI's `load_image`).

## Notes

Moved from the Tasks page, where it was still listed: its text says most of it is done.
