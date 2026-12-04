# fabric_mp3

Fabric Media's MP3 decoder: MPEG-1, 2 and 2.5 audio, Layers I, II and III, ported from [minimp3](https://github.com/lieff/minimp3) (public domain under CC0 1.0) to safe Rust. Part of [Fabric Media](https://github.com/Wyrdloom/FabricMedia).

`src/tables.rs` is written from minimp3's source by `gen_tables.py`: `python3 gen_tables.py minimp3.h src/tables.rs`.
