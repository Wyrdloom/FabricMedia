---
id: "e5fqk2fh56"
type: "task"
name: "Test MP3 Layer I with our own encoder"
tags:
  - "solution:decode-opus-fec-and-other-rates-and-test-mp3-layer-i"
  - "status:in-review"
order: "6d3"
created: "2026-12-10T05:45:50Z"
updated: "2026-12-10T05:45:50Z"
---

## Summary

(2026-12-10, Claude.) `FabricMp3/tests/fixtures/make_layer1.py` is a small Layer I encoder of our own (subband samples written directly, every allocation and scale factor used, padding, joint stereo's shared subbands): stereo 48 kHz, joint stereo 44.1 kHz and mono 32 kHz files, with ffmpeg's `mp1float` decode of each. `layer_i_decodes_as_ffmpeg_decodes_it` decodes them within 2e-4 of ffmpeg.

## To check

- Run the script again (`python3 make_layer1.py` in that folder) if the files should be remade: it needs ffmpeg only for the reference decode.
