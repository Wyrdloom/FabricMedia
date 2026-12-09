---
id: "0z6v1bbend"
type: "solution"
name: "Play Fabric Engine's sounds with fabric_audio"
tags:
  - "status:planned"
  - "problem:fabric-engine-plays-its-sounds-with-rodio"
order: "k6"
created: "2026-12-09T23:11:16Z"
updated: "2026-12-09T23:11:16Z"
---

## Summary

Fabric Engine plays its sounds with `rodio` today: once audio output works on Windows and macOS, it plays them with `fabric_audio` and its sounds are decoded by Fabric Media.

## Notes

Waits for audio output to be checked on Windows and macOS.
