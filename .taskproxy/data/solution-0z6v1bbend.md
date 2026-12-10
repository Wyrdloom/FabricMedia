---
id: "0z6v1bbend"
type: "solution"
name: "Play Fabric Engine's sounds with fabric_audio"
tags:
  - "status:in-review"
  - "problem:fabric-engine-plays-its-sounds-with-rodio"
order: "k6"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-10T05:46:17Z"
---

## Summary

Fabric Engine plays its sounds with `rodio` today: once audio output works on Windows and macOS, it plays them with `fabric_audio` and its sounds are decoded by Fabric Media.

## Notes

Waits for audio output to be checked on Windows and macOS. (2026-12-10: built ahead of that, at Erik's request; on Linux it plays through ALSA.)

## Done

(2026-12-10, Claude.) Fabric Media's side: `fabric_audio::Mixer` plays any number of sounds at once (each a `Source` with its own rate, channels, volume and speed), with unit tests and an end-to-end test on ALSA's `null` device. Fabric Engine's side (Libraries/FabricEngine, uncommitted): `rodio` is gone; `src/audio.rs` plays every sound and the music through the mixer, and decodes the synth's WAVs with `fabric_wav`; `src/music.rs`'s stream is a `fabric_audio::Source`. Fabric Engine takes `fabric_audio` and `fabric_wav` from crates.io, built from the local Fabric Media by its machine-only `.cargo/config.toml` patch, as `fabric_ui`. Parts: the tasks under this solution.

## To check

- Play a game on Fabric Engine on Linux (Faryn, or the Creator's Player mode): footsteps, hits, sounds to one side, music, and previews in the sound bank and Music Studio all sound as they did with rodio.
- Windows and macOS: still waits for audio output to be checked there ("Fabric Media's Windows and macOS code has never run").
- Publishing: Fabric Engine needs `fabric_audio` published with the mixer, and its requirement raised to that release, before it builds anywhere without the local patch.
