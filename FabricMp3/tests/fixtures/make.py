#!/usr/bin/env python3
"""Makes MP3s with LAME (through ffmpeg), and MP2s (Layer II) with ffmpeg's own encoder, from known samples, and what ffmpeg's own decoder makes of each (`.f32`).
Run it from this folder."""
import os, subprocess

def sample(n, c):
    return (n * 37 + c * 500) % 2000 - 1000 + (n % 97) * (c + 1) + ((n * n) % 7919) - 3960

def make(name, rate, channels, args, codec="libmp3lame", ext="mp3"):
    raw = bytearray()
    for n in range(rate // 2):
        for c in range(channels):
            raw += max(-32768, min(32767, sample(n, c) * 4)).to_bytes(2, "little", signed=True)
    open("t.raw", "wb").write(bytes(raw))
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "s16le", "-ar", str(rate), "-ac", str(channels), "-i", "t.raw",
                    "-c:a", codec] + args + [name + "." + ext], check=True)
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", name + "." + ext, "-f", "f32le", "-c:a", "pcm_f32le", name + ".f32"], check=True)
    os.remove("t.raw")

make("stereo44_cbr", 44100, 2, ["-b:a", "128k"])
make("joint44_vbr", 44100, 2, ["-q:a", "2", "-joint_stereo", "1"])
make("mono22", 22050, 1, ["-b:a", "48k"])
make("mono8", 8000, 1, ["-b:a", "16k"])
make("layer2_stereo48", 48000, 2, ["-b:a", "192k"], "mp2", "mp2")
make("layer2_mono24", 24000, 1, ["-b:a", "48k"], "mp2", "mp2")
