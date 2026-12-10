# fabric_opus

Fabric Media's Opus decoder: SILK, CELT and hybrid packets, every frame packing, mode switches with their redundant frames, and multistream (surround) packets, decoded to `f32` samples at 48 kHz, or at 8, 12, 16 or 24 kHz (`Decoder::with_rate`), in safe Rust with no dependencies. A lost packet is concealed, or decoded from the forward error correction (LBRR) copy of it in the packet after (`Decoder::decode_fec`), which `decode_packets` does for a packet that can't be decoded. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

The decoder is ported from the reference implementation in [RFC 6716](https://www.rfc-editor.org/rfc/rfc6716) (Definition of the Opus Audio Codec), with the fixes [RFC 8251](https://www.rfc-editor.org/rfc/rfc8251) makes to it. That code is Copyright 1994-2012 IETF Trust, Xiph.Org, Skype Limited, Octasic, Jean-Marc Valin, Timothy B. Terriberry, CSIRO, Gregory Maxwell, Mark Borgerding and Erik de Castro Lopo, and is used under its BSD licence, in `LICENSE-OPUS`. The rest of the crate is MIT or Apache-2.0.

`src/celt/tables.rs` and `src/silk/tables.rs` are written from the reference implementation's source by `gen_tables.py`: extract the reference code (RFC 6716 section A, or `opus-rfc6716.tar.gz`), then run `python3 gen_tables.py path/to/opus-rfc6716` from this folder.

The test files in `tests/fixtures` are made by the scripts there, run from that folder (no test reaches the network):

- `make.py` (`python3 make.py`): Opus files encoded by ffmpeg's libopus from made-up sound, and libopus's 48 kHz decode of each (`.f32`).
- `make_rates_fec.py` (`python3 make_rates_fec.py`, after `make.py`), with libopus itself through Python's ctypes: libopus's decode of `make.py`'s files at 8, 12, 16 and 24 kHz (`<name>.<rate>.f32`); and the forward error correction files, made-up voiced sound encoded by libopus with in-band FEC on (`fec_*.opus`), the packets taken as lost (`fec_*.lost`: ones whose next packet copies every SILK frame of them, read from its LBRR flags), and libopus's decode with those packets decoded from the next packet's copy (`fec_*.<rate>.f32`).
