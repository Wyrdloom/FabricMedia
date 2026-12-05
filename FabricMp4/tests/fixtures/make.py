#!/usr/bin/env python3
"""Makes FLAC in MP4 from known samples (`sample`, as the tests work them out). Run it from this folder."""
import os, subprocess

def sample(n, c):
    return (n * 37 + c * 500) % 2000 - 1000 + (n % 97) * (c + 1)

raw = bytearray()
for n in range(22050):
    for c in range(2):
        raw += sample(n, c).to_bytes(2, "little", signed=True)
open("t.raw", "wb").write(bytes(raw))
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "s16le", "-ar", "44100", "-ac", "2", "-i", "t.raw",
                "-c:a", "flac", "-strict", "-2", "flac.mp4"], check=True)
os.remove("t.raw")

# MP3 copied in, from FabricMp3's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricMp3/tests/fixtures/stereo44_cbr.mp3", "-c:a", "copy", "mp3.mp4"], check=True)

# Opus copied in, from FabricOpus's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricOpus/tests/fixtures/celt_stereo.opus", "-c:a", "copy", "opus.mp4"], check=True)

# Vp9 copied in, from FabricVp9's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricVp9/tests/fixtures/inter.ivf", "-c", "copy", "vp9.mp4"], check=True)

# Av1 copied in, from FabricAv1's fixture (run its make.py first)
subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", "../../../FabricAv1/tests/fixtures/inter.ivf", "-c", "copy", "av1.mp4"], check=True)

# The same VP9 and Opus fragmented, as streaming and recording write them: a fragment from each key frame, an empty
# movie, offsets from each fragment
for name in ["vp9", "opus"]:
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-i", f"{name}.mp4", "-c", "copy",
                    "-movflags", "frag_keyframe+empty_moov+default_base_moof", "-frag_duration", "200000", f"{name}_fragmented.mp4"], check=True)
