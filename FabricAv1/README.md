# fabric_av1

Fabric Media's AV1 decoder, in safe Rust with no dependencies: the main profile (8 and 10-bit 4:2:0 and monochrome) and the high profile (4:4:4) to YUV pictures, bit-exact with libaom and dav1d, film grain included. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

The decoder is ported from the decoding process of the [AV1 Bitstream & Decoding Process Specification](https://aomediacodec.github.io/av1-spec/) (the Alliance for Open Media), with libaom's decoder as the reference where the specification left a question. libaom is Copyright (c) 2016, Alliance for Open Media, under the BSD 2-Clause licence in `LICENSE-AV1` and the Alliance for Open Media Patent License 1.0 in `PATENTS-AV1`. The crate itself is MIT OR Apache-2.0.

It takes temporal units of OBUs in the low-overhead format (as WebM, MP4 and IVF carry them; the `ivf` module reads IVF files) and reads `av1C` configuration records (Matroska's CodecPrivate, MP4's `av1C` box). The professional profile (12-bit, 4:2:2) and Annex B's length-delimited format are refused with an error.

`src/tables.rs` and `src/default_cdfs.rs` are written from the specification's markdown source (github.com/AOMediaCodec/av1-spec) by `gen_tables.py`: `python3 gen_tables.py path/to/av1-spec src/tables.rs src/default_cdfs.rs`. The test files in `tests/fixtures` are made by `make.py` there, with ffmpeg's libaom, SVT-AV1 and rav1e encoders, and dav1d (checked against libaom) for the reference pictures.
