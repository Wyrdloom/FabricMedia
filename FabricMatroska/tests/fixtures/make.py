#!/usr/bin/env python3
"""Makes FLAC in Matroska from known samples (`sample`, as the tests work them out), and Vorbis in WebM with what
ffmpeg's decoder makes of it (`.f32`). Run it from this folder."""
import os, subprocess

def sample(n, c):
    return (n * 37 + c * 500) % 2000 - 1000 + (n % 97) * (c + 1)

raw = bytearray()
for n in range(22050):
    for c in range(2):
        raw += sample(n, c).to_bytes(2, "little", signed=True)
open("t.raw", "wb").write(bytes(raw))
base = ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "s16le", "-ar", "44100", "-ac", "2", "-i", "t.raw"]
subprocess.run(base + ["-c:a", "flac", "flac.mkv"], check=True)
subprocess.run(base + ["-c:a", "libvorbis", "-q:a", "4", "vorbis.webm"], check=True)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "vorbis.webm", "-f", "f32le", "-c:a", "pcm_f32le", "vorbis.f32"], check=True)
os.remove("t.raw")

# MP3 copied in, from FabricMp3's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricMp3/tests/fixtures/stereo44_cbr.mp3", "-c:a", "copy", "mp3.mka"], check=True)

# Opus copied in, from FabricOpus's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricOpus/tests/fixtures/celt_stereo.opus", "-c:a", "copy", "opus.webm"], check=True)

# VP8 with Opus in WebM, from FabricVp8's and FabricOpus's fixtures (run their make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricVp8/tests/fixtures/inter.ivf", "-i", "../../../FabricOpus/tests/fixtures/celt_stereo.opus", "-c", "copy", "vp8.webm"], check=True)

# Vp9 copied in, from FabricVp9's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricVp9/tests/fixtures/inter.ivf", "-c", "copy", "vp9.webm"], check=True)

# Av1 copied in, from FabricAv1's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricAv1/tests/fixtures/inter.ivf", "-c", "copy", "av1.webm"], check=True)
