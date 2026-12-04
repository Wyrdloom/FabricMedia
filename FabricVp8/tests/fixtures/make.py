#!/usr/bin/env python3
"""Makes the VP8 files the tests decode, with ffmpeg's libvpx encoder from ffmpeg's made-up sources, written as IVF,
and what libvpx's own decoder makes of each (`.yuv`: every shown frame's Y, U and V planes, 8-bit 4:2:0, cropped to
the picture), which the tests compare against byte for byte. ffmpeg's own VP8 decoder is checked to agree. Run it from
this folder: python3 make.py"""
import os, subprocess

def run(*args):
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args], check=True)

def make(name, source, size, frames, *settings, passes=1):
    for p in range(1, passes + 1):
        two = ["-pass", str(p), "-passlogfile", f"{name}.log"] if passes == 2 else []
        run("-f", "lavfi", "-i", f"{source}=size={size}:rate=10", "-frames:v", str(frames), "-pix_fmt", "yuv420p",
            "-c:v", "libvpx", *settings, *two, "-f", "ivf", f"{name}.ivf")
    if passes == 2:
        os.remove(f"{name}.log-0.log")
    run("-c:v", "libvpx", "-i", f"{name}.ivf", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p",
        f"{name}.yuv")
    run("-c:v", "vp8", "-i", f"{name}.ivf", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p",
        f"{name}.check.yuv")
    same = open(f"{name}.yuv", "rb").read() == open(f"{name}.check.yuv", "rb").read()
    os.remove(f"{name}.check.yuv")
    if not same:
        raise SystemExit(f"{name}: libvpx and ffmpeg's VP8 decoder disagree")

# Key frames only
make("key_frames", "testsrc2", "64x48", 3, "-g", "1", "-b:v", "300k")
# Inter frames with motion
make("inter", "testsrc2", "96x64", 10, "-b:v", "200k")
# Eight token partitions
make("partitions", "mandelbrot", "80x64", 6, "-slices", "8", "-b:v", "400k")
# Two token partitions, realtime (cyclic refresh, which uses segments)
make("realtime", "testsrc2", "112x80", 8, "-slices", "2", "-deadline", "realtime", "-cpu-used", "8",
     "-b:v", "60k", "-error-resilient", "1")
# Alt-ref and golden frames, some not shown (two passes, as libvpx makes alt-ref frames only then)
make("altref", "testsrc2", "64x48", 20, "-auto-alt-ref", "1", "-lag-in-frames", "16", "-b:v", "150k", passes=2)
# Other profiles (bilinear, simple loop filter, full-pixel chroma) at an odd size; profile 1 at a low rate, so its
# simple loop filter has something to do
make("profile1", "testsrc2", "76x52", 8, "-vf", "scale=75:51", "-profile:v", "1", "-b:v", "20k", "-qmin", "40")
make("profile2", "mandelbrot", "75x51", 6, "-profile:v", "2", "-b:v", "150k")
make("profile3", "testsrc2", "76x52", 6, "-vf", "scale=75:51", "-profile:v", "3", "-b:v", "150k")
# High and low quality, a loop filter with sharpness
make("high_quality", "mandelbrot", "64x48", 4, "-crf", "4", "-b:v", "4M", "-qmin", "0", "-qmax", "4")
make("low_quality", "testsrc2", "96x64", 10, "-qmin", "56", "-qmax", "63", "-b:v", "20k", "-sharpness", "5")
