# fabric_vp8

Fabric Media's VP8 decoder, in safe Rust with no dependencies: key and inter frames to YUV 4:2:0 pictures, bit-exact with libvpx. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

The decoder is ported from the reference decoder in [RFC 6386](https://www.rfc-editor.org/rfc/rfc6386) ("VP8 Data Format and Decoding Guide", section 20), Copyright (c) 2010, 2011 Google Inc., under its BSD-style licence, in `LICENSE-VP8`, and its patent grant, in `PATENTS-VP8`. The crate itself is MIT OR Apache-2.0.

`src/tables.rs` is written from the RFC's text by `gen_tables.py`: `python3 gen_tables.py rfc6386.txt src/tables.rs`. The test files in `tests/fixtures` are made by `make.py` there, with ffmpeg's libvpx encoder.
