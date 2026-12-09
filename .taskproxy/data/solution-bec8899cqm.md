---
id: "bec8899cqm"
type: "solution"
name: "Decode Opus FEC and other rates, and test MP3 Layer I"
tags:
  - "status:planned"
  - "problem:some-opus-and-mp3-audio-isn-t-decoded-or-tested"
order: "6d"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-09T23:11:16Z"
---

## Summary

Opus's forward error correction (LBRR) and output rates other than 48 kHz aren't decoded yet. MP3's Layer I has no encoder to make test files with here: it shares Layer II's scale factors and synthesis, which are tested. (AAC is decoded by the computer's own decoder, `fabric_system_codecs`, never one of Fabric Media's: it's patent-encumbered.)
