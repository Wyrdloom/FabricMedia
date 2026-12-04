#!/usr/bin/env python3
"""Makes the AV1 files the tests decode, with ffmpeg's AV1 encoders (libaom, SVT-AV1 and rav1e) from ffmpeg's
made-up sources, written as IVF, and what dav1d makes of each (`.yuv`: every shown frame's planes in the stream's own
format, cropped to the picture), which the tests compare against byte for byte. libaom's decoder is checked to agree.
Run it from this folder: python3 make.py"""
import os, subprocess

def run(*args):
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args], check=True)

def make(name, source, size, frames, encoder, *settings, pix_fmt="yuv420p", vf=None):
    filters = ["-vf", vf] if vf else []
    run("-f", "lavfi", "-i", f"{source}=size={size}:rate=10", "-frames:v", str(frames), *filters, "-pix_fmt", pix_fmt,
        "-c:v", encoder, *settings, "-f", "ivf", f"{name}.ivf")
    for decoder, out in [("libdav1d", f"{name}.yuv"), ("libaom-av1", f"{name}.check.yuv")]:
        run("-c:v", decoder, "-i", f"{name}.ivf", "-fps_mode", "passthrough", "-noautoscale", "-f", "rawvideo", "-pix_fmt",
            pix_fmt, out)
    same = open(f"{name}.yuv", "rb").read() == open(f"{name}.check.yuv", "rb").read()
    os.remove(f"{name}.check.yuv")
    if not same:
        raise SystemExit(f"{name}: dav1d and libaom disagree")

aom = ["libaom-av1", "-cpu-used", "4"]
# Key frames only
make("intra", "testsrc2", "64x48", 3, *aom, "-g", "1", "-crf", "30")
# Inter frames with motion, alt-refs that aren't shown, then shown again (show_existing_frame)
make("inter", "testsrc2", "96x64", 10, *aom, "-crf", "35")
# An odd size
make("odd_size", "mandelbrot", "75x51", 6, *aom, "-crf", "30")
# Four tiles, with quantizer and loop filter deltas
make("tiles", "testsrc2", "160x96", 4, *aom, "-crf", "35", "-tile-columns", "1", "-tile-rows", "1", "-aom-params",
     "deltaq-mode=1:delta-lf-mode=1")
# Lossless (the Walsh-Hadamard transform)
make("lossless", "testsrc2", "64x48", 3, *aom, "-aom-params", "lossless=1")
# 10-bit
make("ten_bit", "mandelbrot", "96x64", 6, *aom, "-crf", "30", pix_fmt="yuv420p10le")
# Monochrome
make("monochrome", "testsrc2", "64x48", 4, *aom, "-crf", "30", pix_fmt="gray")
# 4:4:4 (the high profile)
make("four_four_four", "testsrc2", "64x48", 3, *aom, "-crf", "30", pix_fmt="yuv444p")
# Screen content: palettes (intra block copy needs a wider picture, below)
make("screen", "testsrc", "96x64", 3, *aom, "-crf", "30", "-g", "1", "-aom-params", "tune-content=screen:enable-palette=1:enable-intrabc=1")
# CDEF and loop restoration both on, and both off
make("filters_on", "mandelbrot", "96x64", 4, *aom, "-crf", "40", "-enable-cdef", "1", "-enable-restoration", "1")
make("filters_off", "mandelbrot", "96x64", 4, *aom, "-crf", "40", "-enable-cdef", "0", "-enable-restoration", "0")
# Super-resolution, a fixed denominator (libaom's encoder only takes it from its own command line, SVT-AV1 here)
make("superres", "testsrc2", "128x96", 4, "libsvtav1", "-preset", "8", "-crf", "35", "-svtav1-params",
     "superres-mode=1:superres-denom=12")
# Film grain from denoising a noisy source
make("film_grain", "testsrc2", "96x64", 4, *aom, "-crf", "30", "-denoise-noise-level", "25", vf="noise=alls=20:allf=t")
# 128x128 superblocks and quantizer matrices
make("big_superblocks", "mandelbrot", "160x128", 3, *aom, "-crf", "30", "-aom-params", "sb-size=128:enable-qm=1:qm-min=2")
# Compound tools: wedges, difference weights, distance weights, inter-intra, OBMC and local warps (the slowest
# setting, so libaom tries them all)
make("compound_tools", "testsrc2", "128x96", 10, "libaom-av1", "-cpu-used", "0", "-crf", "25", "-lag-in-frames", "16",
     "-enable-dist-wtd-comp", "1")
# Global motion: a zoom
make("zoom", "mandelbrot", "96x64", 8, "libaom-av1", "-cpu-used", "1", "-crf", "25", "-enable-global-motion", "1")
# Intra block copy: a picture made of the same strip twice, wide enough for the copy's delay
make("intrabc", "testsrc", "320x64", 1, "libaom-av1", "-cpu-used", "1", "-crf", "20", "-enable-intrabc", "1",
     "-aom-params", "tune-content=screen", vf="split[a][b];[a][b]vstack")
# Frames of different sizes predicting from each other (scaled references)
make("resize", "testsrc2", "128x96", 8, "libsvtav1", "-preset", "8", "-crf", "35", "-svtav1-params", "resize-mode=2")
# Low and high quality
make("low_quality", "testsrc2", "96x64", 8, *aom, "-crf", "63", "-aom-params", "deltaq-mode=1:delta-lf-mode=1")
make("high_quality", "mandelbrot", "64x48", 3, *aom, "-crf", "4")
# Other encoders
make("svt", "testsrc2", "96x64", 8, "libsvtav1", "-preset", "8", "-crf", "35")
make("rav1e", "mandelbrot", "64x48", 6, "librav1e", "-speed", "10", "-qp", "100")
