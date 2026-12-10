---
id: "bec8899cqm"
type: "solution"
name: "Decode Opus FEC and other rates, and test MP3 Layer I"
tags:
  - "status:in-review"
  - "problem:some-opus-and-mp3-audio-isn-t-decoded-or-tested"
order: "6d"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-10T05:46:17Z"
---

## Summary

Opus's forward error correction (LBRR) and output rates other than 48 kHz aren't decoded yet. MP3's Layer I has no encoder to make test files with here: it shares Layer II's scale factors and synthesis, which are tested. (AAC is decoded by the computer's own decoder, `fabric_system_codecs`, never one of Fabric Media's: it's patent-encumbered.)

## Done

(2026-12-10, Claude.) Opus decodes at 8, 12, 16 and 24 kHz as well as 48 (`Decoder::with_rate`, `MultistreamDecoder::with_rate`), and decodes a lost packet from the forward error correction (LBRR) copy in the packet after it (`decode_fec`), which `decode_packets` uses for a packet that can't be decoded. MP3's Layer I is tested on files a small Layer I encoder of our own writes. Each fixture is made by a script beside it (no test reaches the network): `FabricOpus/tests/fixtures/make_rates_fec.py` (libopus through ctypes: its decode of `make.py`'s files at each rate, and voiced sound encoded with FEC, its losses picked from the LBRR flags, and libopus's decode of it with those losses), and `FabricMp3/tests/fixtures/make_layer1.py` (our own Layer I encoder, with ffmpeg's decode). Parts: the tasks under this solution.

## To check

- `cargo test -p fabric_opus` and `cargo test -p fabric_mp3` (Publish runs them): the new tests are `other_rates_decode_as_libopus_decodes_them`, `rates_opus_does_not_decode_to_are_refused`, `silk_fec_decodes_as_libopus_decodes_it`, `hybrid_fec_decodes_close_to_libopus`, `a_damaged_packet_is_made_up_from_the_next_packets_copy` (FabricOpus/tests/files.rs), the decoder and resampler unit tests, and `layer_i_decodes_as_ffmpeg_decodes_it` (FabricMp3/tests/files.rs).
- SILK matches libopus exactly at every rate and with FEC; a hybrid packet's copy has SILK's band only, so CELT's band above it is concealed and differs from libopus's by up to 2e-4 there.
- A breaking change for anyone matching every `OpusError`: it has a `BadRate` now.
- The fixtures add about 0.9 MB to `FabricOpus/tests/fixtures` and 0.18 MB to `FabricMp3/tests/fixtures` (left out of the crates' packages).
