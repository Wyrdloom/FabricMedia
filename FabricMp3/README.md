# fabric_mp3

Fabric Media's MP3 decoder: MPEG-1, 2 and 2.5 audio, Layers I, II and III, ported from [minimp3](https://github.com/lieff/minimp3) (public domain under CC0 1.0) to safe Rust. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

`src/tables.rs` is written from minimp3's source by `gen_tables.py`: `python3 gen_tables.py minimp3.h src/tables.rs`.

The test files in `tests/fixtures` are made by the scripts there, run from that folder, each with ffmpeg's own decode of every file (`.f32`) to compare against: `make.py` encodes MP3s with LAME and MP2s (Layer II) with ffmpeg; `make_layer1.py` writes MP1s (Layer I: stereo, joint stereo and mono) with a small Layer I encoder of its own, as nothing at hand encodes Layer I.
