# fabric_vp9

Fabric Media's VP9 decoder, in safe Rust with no dependencies: profiles 0 to 3 (4:2:0, 4:2:2, 4:4:0 and 4:4:4 at 8, 10 and 12 bits) to YUV pictures, bit-exact with libvpx. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

The decoder follows the [VP9 Bitstream & Decoding Process Specification](https://www.webmproject.org/vp9/) (v0.6, 31 March 2016, from the WebM project), and libvpx's VP9 decoder (Copyright (c) 2010 The WebM project authors) where the specification is unclear, under libvpx's BSD-style licence, in `LICENSE-VP9`, and its patent grant, in `PATENTS-VP9`. The crate itself is MIT OR Apache-2.0.

`src/tables.rs` is written from the specification's text by `gen_tables.py`, which also checks the scan orders, their neighbours and the Pareto table against libvpx's `vp9_scan.c` and `vp9_entropy.c`: with the specification's PDF as text (`pdftotext -layout vp9-bitstream-specification-v0.6-20160331-draft.pdf spec.txt`), run `python3 gen_tables.py spec.txt vp9_scan.c vp9_entropy.c src/tables.rs`. The test files in `tests/fixtures` are made by `make.py` there, with ffmpeg's libvpx encoder (and libvpx's `vpxenc` for the stream that changes size).
