---
id: "2e9xy8qdw2"
type: "task"
name: "Play Fabric Engine's sounds through fabric_audio"
tags:
  - "solution:play-fabric-engine-s-sounds-with-fabric-audio"
  - "status:in-review"
order: "k62"
created: "2026-12-10T05:45:50Z"
updated: "2026-12-10T05:45:50Z"
---

## Summary

(2026-12-10, Claude.) In Libraries/FabricEngine, `rodio` is gone: `audio.rs`'s thread opens a `fabric_audio::Mixer` (48 kHz stereo) on the default device, plays each sound (the synth's WAVs, decoded by `fabric_wav`) at its gain and pitch (as speed), placed sounds as stereo, and the music's `Stream` as a never-ending `fabric_audio::Source`; `mix` and the recording's soundtrack decode with `fabric_wav` too. `fabric_audio` and `fabric_wav` are crates.io dependencies, built from the local Fabric Media through FabricEngine's machine-only `.cargo/config.toml` patch, as `fabric_ui` is. `sounds_decode_to_one_channel_at_their_rate` (audio.rs) tests the decoding; music.rs's two old clippy warnings are fixed.

## To check

- Play a game or the Creator on Linux: footsteps, hits, placed sounds left and right, music, and previews in the sound bank and Music Studio.
- Windows and macOS: audio output there hasn't been checked yet (Fabric Media's Windows and macOS code has never run).
- Before FabricEngine is pushed or published, `fabric_audio` needs publishing with the mixer, and FabricEngine's requirement raised to that release.
