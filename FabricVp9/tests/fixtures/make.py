#!/usr/bin/env python3
"""Makes the VP9 files the tests decode, with libvpx's encoder (through ffmpeg, or vpxenc for the stream that changes
size) from ffmpeg's made-up sources, written as IVF, and what libvpx's own decoder makes of each: `.yuv`, every shown
frame's Y, U and V planes in the stream's own format (8 bits a sample, or 16 bits little-endian above 8 bits), cropped
to the picture, which the tests compare against byte for byte. ffmpeg's own VP9 decoder is checked to agree. The
stream whose size changes is kept as an MD5 a frame (`.md5`: the frame's width, height and the MD5 of its planes), as
its frames are too large to keep whole. Frames are made with frame parallel mode off unless a file is about that mode,
as libvpx turns it on by default, and then no probabilities adapt between frames. Run it from this folder:
python3 make.py"""
import glob, hashlib, os, shutil, subprocess

def run(*args):
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args], check=True)

def decode(name, decoder, pix_fmt, out):
    run("-c:v", decoder, "-i", f"{name}.ivf", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", pix_fmt, out)

def make(name, source, size, frames, *settings, pix_fmt="yuv420p", passes=1):
    if "-frame-parallel" not in settings:
        settings = (*settings, "-frame-parallel", "0")
    for p in range(1, passes + 1):
        two = ["-pass", str(p), "-passlogfile", f"{name}.log"] if passes == 2 else []
        run("-f", "lavfi", "-i", f"{source}=size={size}:rate=10", "-frames:v", str(frames), "-pix_fmt", pix_fmt,
            "-c:v", "libvpx-vp9", *settings, *two, "-f", "ivf", f"{name}.ivf")
    if passes == 2:
        os.remove(f"{name}.log-0.log")
    decode(name, "libvpx-vp9", pix_fmt, f"{name}.yuv")
    decode(name, "vp9", pix_fmt, f"{name}.check.yuv")
    same = open(f"{name}.yuv", "rb").read() == open(f"{name}.check.yuv", "rb").read()
    os.remove(f"{name}.check.yuv")
    if not same:
        raise SystemExit(f"{name}: libvpx and ffmpeg's VP9 decoder disagree")

def frames_of(name, decoder, folder):
    """Each shown frame at its own size, one file a frame, in order."""
    shutil.rmtree(folder, ignore_errors=True)
    os.mkdir(folder)
    run("-c:v", decoder, "-i", f"{name}.ivf", "-noautoscale", "-fps_mode", "passthrough", "-c:v", "rawvideo",
        "-pix_fmt", "yuv420p", "-f", "image2", f"{folder}/%04d.yuv")
    files = sorted(glob.glob(f"{folder}/*.yuv"))
    data = [open(f, "rb").read() for f in files]
    shutil.rmtree(folder)
    return data

def make_resized(name, size, frames):
    """A stream that drops to a smaller size part way through, its later inter frames predicted from larger ones:
    libvpx's realtime encoder does this by itself when the rate is far too low."""
    w, h = size.split("x")
    run("-f", "lavfi", "-i", f"mandelbrot=size={size}:rate=10", "-frames:v", str(frames), "-pix_fmt", "yuv420p",
        "-f", "rawvideo", f"{name}.src.yuv")
    subprocess.run(["vpxenc", "--codec=vp9", "-w", w, "-h", h, "--fps=1/1", "--ivf", "--passes=1", "--end-usage=cbr",
                    "--target-bitrate=2", "--lag-in-frames=0", "--frame-parallel=0", "--rt", "--cpu-used=8", "--resize-allowed=1",
                    "--buf-sz=200", "--buf-initial-sz=100", "--buf-optimal-sz=100", "--min-q=50", "--quiet",
                    "-o", f"{name}.ivf", f"{name}.src.yuv"], check=True, stderr=subprocess.DEVNULL)
    os.remove(f"{name}.src.yuv")
    libvpx = frames_of(name, "libvpx-vp9", f"{name}.a")
    if libvpx != frames_of(name, "vp9", f"{name}.b"):
        raise SystemExit(f"{name}: libvpx and ffmpeg's VP9 decoder disagree")
    # The size of each frame, from its length (4:2:0, so 1.5 bytes a pixel) and the sizes the stream can have
    sizes = {(int(w), int(h))}
    probe = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "frame=width,height", "-of", "csv=p=0",
                            f"{name}.ivf"], check=True, capture_output=True, text=True).stdout.split()
    sizes = [tuple(int(v) for v in line.split(",")) for line in probe]
    if len(sizes) != len(libvpx) or len(set(sizes)) < 2:
        raise SystemExit(f"{name}: the stream doesn't change size")
    with open(f"{name}.md5", "w") as out:
        for (fw, fh), frame in zip(sizes, libvpx):
            out.write(f"{fw} {fh} {hashlib.md5(frame).hexdigest()}\n")

# Key frames only
make("key_frames", "testsrc2", "64x48", 3, "-g", "1", "-b:v", "300k")
# Inter frames with motion
make("inter", "testsrc2", "96x64", 8, "-b:v", "200k")
# An odd size, cropped from whole 8x8 blocks
make("odd_size", "mandelbrot", "75x51", 6, "-b:v", "150k")
# Two tile columns (a width of 8 superblocks or more) and two tile rows
make("tiles", "testsrc2", "456x72", 2, "-tile-columns", "1", "-tile-rows", "1", "-b:v", "400k")
# Rows encoded on threads of their own
make("row_mt", "mandelbrot", "96x64", 4, "-row-mt", "1", "-threads", "4", "-tile-columns", "0", "-b:v", "200k")
# Lossless: the Walsh-Hadamard transform
make("lossless", "testsrc2", "64x48", 4, "-lossless", "1")
# Alt-ref frames that aren't shown, in superframes, and compound prediction (two passes, as libvpx makes alt-ref
# frames only then); then several layers of alt-ref frames, which libvpx shows again with show_existing_frame
make("altref", "mandelbrot", "48x32", 20, "-auto-alt-ref", "1", "-lag-in-frames", "16", "-arnr-maxframes", "0",
     "-b:v", "15k", passes=2)
make("altref_layers", "mandelbrot", "48x32", 20, "-auto-alt-ref", "6", "-lag-in-frames", "25", "-b:v", "15k",
     passes=2)
# Probabilities not adapted after each frame, and error resilient frames
make("frame_parallel", "testsrc2", "96x64", 6, "-frame-parallel", "1", "-b:v", "200k")
make("error_resilient", "mandelbrot", "96x64", 6, "-error-resilient", "1", "-b:v", "200k")
# Segments: cyclic refresh in realtime mode, and quantizers by variance
make("segments_cyclic", "testsrc2", "96x64", 8, "-aq-mode", "3", "-deadline", "realtime", "-cpu-used", "8",
     "-b:v", "60k")
make("segments_variance", "mandelbrot", "96x64", 4, "-aq-mode", "1", "-b:v", "200k")
# High and low quality, a loop filter with sharpness
make("high_quality", "mandelbrot", "64x48", 4, "-crf", "4", "-b:v", "4M", "-qmin", "0", "-qmax", "4")
make("low_quality", "testsrc2", "96x64", 6, "-qmin", "56", "-qmax", "63", "-b:v", "20k", "-sharpness", "5")
# Profile 1: 4:4:4 (at an odd size: testsrc2 makes only even sizes, so it's scaled), 4:2:2 and 4:4:0
make("profile1_444", "testsrc2", "76x52", 6, "-vf", "scale=75:51", "-b:v", "200k", pix_fmt="yuv444p")
make("profile1_422", "mandelbrot", "64x48", 4, "-b:v", "200k", pix_fmt="yuv422p")
make("profile1_440", "testsrc2", "64x48", 4, "-b:v", "200k", pix_fmt="yuv440p")
# Profile 2: 10 and 12 bits; profile 3: 10-bit 4:4:4
make("profile2_10bit", "testsrc2", "64x48", 6, "-b:v", "200k", pix_fmt="yuv420p10le")
make("profile2_12bit", "mandelbrot", "64x48", 4, "-b:v", "200k", pix_fmt="yuv420p12le")
make("profile3_444_10bit", "testsrc2", "64x48", 4, "-b:v", "200k", pix_fmt="yuv444p10le")
# A size change part way through: inter frames predicted from scaled reference frames
make_resized("resize", "480x272", 8)
