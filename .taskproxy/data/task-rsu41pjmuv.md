---
id: "rsu41pjmuv"
type: "task"
name: "Add a mixer to fabric_audio"
tags:
  - "solution:play-fabric-engine-s-sounds-with-fabric-audio"
  - "status:in-review"
order: "k61"
created: "2026-12-10T05:45:50Z"
updated: "2026-12-10T05:45:50Z"
---

## Summary

(2026-12-10, Claude.) `fabric_audio::Mixer` plays any number of sounds at once on one output from a thread of its own: each a `Source` (`Samples` in memory, or a stream such as Fabric Engine's music) with its own rate, channels, volume and speed, turned to the output's rate (in a straight line between samples) and channels, summed and kept within -1 to 1; `stop`, `stop_all`, `playing`, `take_error`. It waits without writing while nothing plays.

## To check

- Unit tests in `FabricAudio/src/mixer.rs` (a stand-in sink the test paces), and `a_mixer_plays_sounds_at_once_on_alsas_null_device` in `e2e/tests/audio_output_linux.rs`.
