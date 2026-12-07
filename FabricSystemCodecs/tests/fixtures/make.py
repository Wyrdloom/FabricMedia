#!/usr/bin/env python3
"""Makes the H.264, HEVC and AAC files the tests decode, with ffmpeg's encoders (libx264, libx265 and its own AAC) from
its made-up sources, and what ffmpeg's own decoders make of each, which the tests compare against: `.yuv` (every frame's
Y, U and V planes, 8-bit 4:2:0, in the order they're shown), `.rgba` (the same frames as ffmpeg turns them into RGBA)
and `.f32` (the sound, interleaved). Run it from this folder: python3 make.py"""
import os, subprocess

def run(*args):
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args], check=True)

# Two seconds of a moving picture, and of a tone (each its own input, then what's made of it)
video = ["-f", "lavfi", "-i", "testsrc2=size=96x72:rate=10:duration=2"]
sound = ["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=2"]
picture = ["-pix_fmt", "yuv420p"]
stereo = ["-ac", "2"]

# H.264 with B-frames (so frames are stored out of the order they're shown), a key frame every 8, 72 lines (not a
# whole number of macroblocks, so the picture is cropped), with AAC sound; the same copied into Matroska
run(*video, *sound, *picture, *stereo, "-c:v", "libx264", "-preset", "medium", "-bf", "3", "-g", "8", "-keyint_min", "8",
    "-sc_threshold", "0", "-c:a", "aac", "-b:a", "96k", "h264_aac.mp4")
run("-i", "h264_aac.mp4", "-c", "copy", "h264_aac.mkv")
# The same fragmented, as streaming and recording write it
run("-i", "h264_aac.mp4", "-c", "copy", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "h264_fragmented.mp4")
# HEVC with B-frames
run(*video, *picture, "-c:v", "libx265", "-x265-params", "log-level=error:bframes=3:keyint=8:min-keyint=8:scenecut=0",
    "-tag:v", "hvc1", "hevc.mp4")
# AAC alone: as ADTS (each frame with a header of its own) and in an M4A
run(*sound, *stereo, "-c:a", "aac", "-b:a", "96k", "aac.aac")
run("-i", "aac.aac", "-c", "copy", "aac.m4a")

for name in ["h264_aac.mp4", "hevc.mp4"]:
    stem = name.split("_")[0].split(".")[0]
    run("-i", name, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", f"{stem}.yuv")
    run("-i", name, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgba", f"{stem}.rgba")
# The sound as ffmpeg decodes it: from ADTS every sample, from MP4 after its edit list (the encoder's delay left off)
run("-i", "aac.aac", "-f", "f32le", "-c:a", "pcm_f32le", "aac.f32")
run("-i", "h264_aac.mp4", "-map", "0:a", "-f", "f32le", "-c:a", "pcm_f32le", "h264_aac.f32")
