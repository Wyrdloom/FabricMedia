---
id: "woi9ssrx8k"
type: "task"
name: "Decode Opus forward error correction (LBRR)"
tags:
  - "solution:decode-opus-fec-and-other-rates-and-test-mp3-layer-i"
  - "status:in-review"
order: "6d2"
created: "2026-12-10T05:45:50Z"
updated: "2026-12-10T05:45:50Z"
---

## Summary

(2026-12-10, Claude.) `Decoder::decode_fec(next_packet, samples)` (and `MultistreamDecoder::decode_fec`) decodes a lost packet from the LBRR copy in the packet after it, as `opus_decode` with `decode_fec` does: SILK reads its LBRR frames (mono, stereo, one to three frames), hybrid conceals CELT's band above, the rest of a longer loss and packets without a copy are concealed. `decode_packets` uses it for a packet that can't be decoded.

## To check

- `fec_*` fixtures: voiced sound encoded by libopus with FEC on, packets whose next packet copies every SILK frame (read from its LBRR flags) taken as lost; `silk_fec_decodes_as_libopus_decodes_it` matches libopus exactly, `hybrid_fec_decodes_close_to_libopus` within 2e-4 (CELT's concealment differs), `a_damaged_packet_is_made_up_from_the_next_packets_copy` shows the gain over concealing.
