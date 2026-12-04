# fabric_opus

Fabric Media's Opus decoder: SILK, CELT and hybrid packets, every frame packing, mode switches with their redundant frames, and multistream (surround) packets, decoded to 48 kHz `f32` samples, in safe Rust with no dependencies. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

The decoder is ported from the reference implementation in [RFC 6716](https://www.rfc-editor.org/rfc/rfc6716) (Definition of the Opus Audio Codec), with the fixes [RFC 8251](https://www.rfc-editor.org/rfc/rfc8251) makes to it. That code is Copyright 1994-2012 IETF Trust, Xiph.Org, Skype Limited, Octasic, Jean-Marc Valin, Timothy B. Terriberry, CSIRO, Gregory Maxwell, Mark Borgerding and Erik de Castro Lopo, and is used under its BSD licence, in `LICENSE-OPUS`. The rest of the crate is MIT or Apache-2.0.

`src/celt/tables.rs` and `src/silk/tables.rs` are written from the reference implementation's source by `gen_tables.py`: extract the reference code (RFC 6716 section A, or `opus-rfc6716.tar.gz`), then run `python3 gen_tables.py path/to/opus-rfc6716` from this folder.

The test files in `tests/fixtures` are made by `make.py` there (`python3 make.py`, from that folder), with ffmpeg and libopus.
