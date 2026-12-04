#!/usr/bin/env python3
"""Makes the Vorbis files the tests decode, with ffmpeg's libvorbis from made-up samples, and what ffmpeg's own
decoder makes of each (`.f32`: 32-bit floats, interleaved), which the tests compare against. Run it from this folder:
python3 make.py"""
import math, os, subprocess

def make(name, rate, channels, frames, quality):
    raw = bytearray()
    for n in range(frames):
        for c in range(channels):
            t = n / rate
            v = 0.3 * math.sin(2 * math.pi * (220 + 110 * c) * t) + 0.2 * math.sin(2 * math.pi * 3000 * t) * math.sin(2 * math.pi * 2 * t)
            if (n // 4410) % 3 == 1:
                v += 0.15 * math.sin(2 * math.pi * 7500 * t)  # a burst, for short blocks
            raw += int(max(-1, min(1, v)) * 32767).to_bytes(2, "little", signed=True)
    open(f"{name}.raw", "wb").write(bytes(raw))
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "s16le", "-ar", str(rate), "-ac", str(channels),
                    "-i", f"{name}.raw", "-c:a", "libvorbis", "-q:a", str(quality), f"{name}.ogg"], check=True)
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", f"{name}.ogg", "-f", "f32le", "-c:a", "pcm_f32le",
                    f"{name}.f32"], check=True)
    os.remove(f"{name}.raw")

make("stereo44", 44100, 2, 22050, 4)
make("mono22", 22050, 1, 11025, 0)
make("stereo48_high", 48000, 2, 12000, 9)
