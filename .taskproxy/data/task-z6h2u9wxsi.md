---
id: "z6h2u9wxsi"
type: "task"
name: "Decode Opus at 8, 12, 16 and 24 kHz"
tags:
  - "solution:decode-opus-fec-and-other-rates-and-test-mp3-layer-i"
  - "status:in-review"
order: "6d1"
created: "2026-12-10T05:45:50Z"
updated: "2026-12-10T05:45:50Z"
---

## Summary

(2026-12-10, Claude.) `fabric_opus::Decoder::with_rate` and `MultistreamDecoder::with_rate` decode at 8, 12, 16, 24 or 48 kHz, as libopus does: SILK's resampler now has every path (a copy, twice the rate, up by the FIR, down by 3/4, 2/3 and 1/2, with libopus's delays and filters, checked against the libopus library's own tables), CELT leaves out the bands above the rate and takes every 2nd to 6th sample, and the mode switches' cross-fades step through the window. Other rates are refused (`OpusError::BadRate`). `decode_packets` stays at 48 kHz, as Ogg's granules count.

## To check

- `FabricOpus/tests/fixtures/make_rates_fec.py` made the `<name>.<rate>.f32` references with libopus through ctypes; `other_rates_decode_as_libopus_decodes_them` compares: SILK exact at every rate, CELT and hybrid within 2e-7.
