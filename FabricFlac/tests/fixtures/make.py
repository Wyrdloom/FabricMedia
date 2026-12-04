#!/usr/bin/env python3
"""Makes the FLAC files the tests decode, from samples `sample()` gives (the tests work out the same ones), with the
`flac` tool at the settings each covers. Run it from this folder: python3 make.py"""
import subprocess

def sample(n, channel, bits):
    """A made-up sample: a few tones and a ramp of whole numbers, different in each channel, within `bits`."""
    top = (1 << (bits - 1)) - 1
    v = ((n * (37 + channel * 11)) % 2000) - 1000 + ((n * n * 13 + channel * 7) % 301) - 150 + (n % 97) * (channel + 1)
    return max(-top - 1, min(top, v * (top // 3000)))

def make(name, rate, channels, bits, frames, args):
    raw = bytearray()
    for n in range(frames):
        for c in range(channels):
            s = sample(n, c, bits)
            raw += s.to_bytes(bits // 8, "little", signed=True)
    with open(f"{name}.raw", "wb") as f:
        f.write(bytes(raw))
    subprocess.run(["flac", "--silent", "--force", "--force-raw-format", "--endian=little", "--sign=signed",
                    f"--channels={channels}", f"--bps={bits}", f"--sample-rate={rate}", *args,
                    "-o", f"{name}.oga" if "--ogg" in args else f"{name}.flac", f"{name}.raw"], check=True)
    import os; os.remove(f"{name}.raw")

make("stereo16_fixed", 44100, 2, 16, 11025, ["-0"])
make("stereo16_lpc", 44100, 2, 16, 11025, ["-8"])
make("mono24", 48000, 1, 24, 6000, ["-5"])
make("stereo16_small_blocks", 22050, 2, 16, 5000, ["-5", "--blocksize=576"])
make("six16", 16000, 6, 16, 2000, ["-5"])
# (FLAC in Ogg, for FabricOgg's tests: moved to FabricOgg/tests/fixtures)
make("ogg_stereo16", 44100, 2, 16, 11025, ["-5", "--ogg"])
