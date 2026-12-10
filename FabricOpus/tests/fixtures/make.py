#!/usr/bin/env python3
"""Makes the Opus files the tests decode, with ffmpeg's libopus from made-up samples, and what libopus's own decoder
makes of each (`.f32`: 32-bit floats at 48 kHz, interleaved, after the pre-skip and trimmed to the last granule), which
the tests compare against. The settings pick each of Opus's modes: SILK at low bitrates with `-application voip`,
hybrid in between, CELT at high bitrates, frame sizes from 2.5 to 60 ms, and a 5.1 file of several streams. Run it
from this folder: python3 make.py"""
import math, os, random, subprocess

random.seed(1)


def speech(t, rate):
    """Something like a voice: a pulse train at a gliding pitch through two resonances, with breathy noise, pauses
    and an unvoiced hiss now and then."""
    out = []
    phase = 0.0
    state = [0.0] * 4
    for n in range(int(t * rate)):
        s = n / rate
        f0 = 120 + 40 * math.sin(2 * math.pi * 1.3 * s)
        phase += f0 / rate
        pulse = 1.0 if phase >= 1.0 else 0.0
        phase -= math.floor(phase)
        syllable = (s * 4) % 1.0
        if syllable > 0.8:
            x = 0.0
        elif syllable > 0.65:
            x = random.uniform(-0.15, 0.15)
        else:
            x = pulse * 0.9 + random.uniform(-0.01, 0.01)
        # two resonances (about 700 Hz and 1800 Hz), as second-order filters
        y = x
        for k, (f, r) in enumerate(((700, 0.97), (1800, 0.95))):
            a1 = 2 * r * math.cos(2 * math.pi * f / rate)
            a2 = -r * r
            v = y + a1 * state[2 * k] + a2 * state[2 * k + 1]
            state[2 * k + 1] = state[2 * k]
            state[2 * k] = v
            y = v * (1 - r)
        out.append(y)
    peak = max(abs(v) for v in out) or 1.0
    return [0.6 * v / peak for v in out]


def music(t, rate, voice=0):
    """Chords and a bright noise burst: CELT's kind of sound."""
    out = []
    for n in range(int(t * rate)):
        s = n / rate
        v = sum(0.12 * math.sin(2 * math.pi * f * (1 + 0.01 * voice) * s) for f in (220, 277, 330, 440, 3520))
        if (s * 5) % 1.0 < 0.1:
            v += random.uniform(-0.2, 0.2)
        out.append(v)
    return out


def write_raw(name, channels, rate):
    data = bytearray()
    for frame in zip(*channels):
        for v in frame:
            data += int(max(-1, min(1, v)) * 32767).to_bytes(2, 'little', signed=True)
    open(f'{name}.raw', 'wb').write(bytes(data))


def encode(name, channels, rate, options, layout=None):
    write_raw(name, channels, rate)
    layout_args = ['-channel_layout', layout] if layout else []
    subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', '-f', 's16le', '-ar', str(rate), '-ac', str(len(channels)),
                    *layout_args, '-i', f'{name}.raw', '-c:a', 'libopus', *options, f'{name}.opus'], check=True)
    os.remove(f'{name}.raw')


def reference(name):
    # (-c:a libopus before -i picks libopus's decoder; flt asks it for floats, not 16-bit samples)
    subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', '-c:a', 'libopus', '-request_sample_fmt', 'flt', '-i', f'{name}.opus',
                    '-f', 'f32le', '-c:a', 'pcm_f32le', f'{name}.f32'], check=True)


def make(name, channels, rate, options, layout=None):
    encode(name, channels, rate, options, layout)
    reference(name)


def ogg_packets(path):
    """Every packet of a one-stream Ogg file."""
    data = open(path, 'rb').read()
    out, cur, i = [], b'', 0
    while i < len(data):
        n = data[i + 26]
        body = i + 27 + n
        for size in data[i + 27:i + 27 + n]:
            cur += data[body:body + size]
            body += size
            if size < 255:
                out.append(cur)
                cur = b''
        i = body
    return out


def crc32(data):
    crc = 0
    for b in data:
        crc ^= b << 24
        for _ in range(8):
            crc = ((crc << 1) ^ 0x04C11DB7) & 0xFFFFFFFF if crc & 0x80000000 else (crc << 1) & 0xFFFFFFFF
    return crc


def write_ogg(path, packets, granules):
    """An Ogg stream of one packet per page."""
    out = bytearray()
    for seq, (p, g) in enumerate(zip(packets, granules)):
        lacing = [255] * (len(p) // 255) + [len(p) % 255]
        flags = 2 if seq == 0 else 4 if seq == len(packets) - 1 else 0
        page = bytearray(b'OggS' + bytes([0, flags]) + g.to_bytes(8, 'little') + (1234).to_bytes(4, 'little') + seq.to_bytes(4, 'little')
                         + bytes(4) + bytes([len(lacing)]) + bytes(lacing) + p)
        page[22:26] = crc32(page).to_bytes(4, 'little')
        out += page
    open(path, 'wb').write(bytes(out))


def samples(packet):
    toc = packet[0]
    config = toc >> 3
    if config < 12:
        size = [480, 960, 1920, 2880][config & 3]
    elif config < 16:
        size = 960 if config & 1 else 480
    else:
        size = 120 << (config & 3)
    count = [1, 2, 2, packet[1] & 0x3F if len(packet) > 1 else 0][toc & 3]
    return size * count


def mode(packet):
    config = packet[0] >> 3
    return 'S' if config < 12 else 'H' if config < 16 else 'C'


if __name__ == '__main__':
    # SILK narrowband, 20 ms
    make('silk_nb_mono', [speech(0.4, 8000)], 8000, ['-application', 'voip', '-b:a', '8k'])
    # SILK mediumband, 10 ms
    make('silk_mb_mono_10ms', [speech(0.3, 12000)], 12000, ['-application', 'voip', '-b:a', '12k', '-frame_duration', '10'])
    # SILK wideband stereo (mid and side), 60 ms frames
    make('silk_stereo_60ms', [speech(0.3, 16000), music(0.3, 16000)], 16000, ['-application', 'voip', '-b:a', '20k', '-frame_duration', '60'])
    # Hybrid stereo: speech at 48 kHz at a middling rate
    make('hybrid_stereo', [speech(0.3, 48000), [0.5 * v for v in speech(0.3, 48000)]], 48000, ['-application', 'voip', '-b:a', '32k'])
    # CELT stereo at a high rate
    make('celt_stereo', [music(0.25, 48000), music(0.25, 48000, 1)], 48000, ['-b:a', '128k'])
    # CELT 2.5 ms frames
    make('celt_mono_2_5ms', [music(0.15, 48000)], 48000, ['-b:a', '96k', '-frame_duration', '2.5'])
    # CELT 60 ms: three 20 ms frames per packet
    make('celt_mono_60ms', [music(0.3, 48000)], 48000, ['-b:a', '64k', '-frame_duration', '60'])
    # 5.1: four streams, two of them coupled
    make('surround51', [music(0.1, 48000, c) for c in range(6)], 48000, ['-b:a', '160k'], layout='5.1')

    # Mode switches. The encoder only switches after a second or so of new sound, so a long file is made, and the packets
    # around each switch (which carry the redundant frames that smooth it) are kept; then a run of SILK packets from a
    # second file, so CELT goes to SILK and SILK to hybrid with no redundancy (the decoder's own cross-fades)
    long_sound = speech(1.5, 48000) + music(1.5, 48000) + speech(1.5, 48000)
    encode('switch_long', [long_sound], 48000, ['-b:a', '24k'])
    encode('switch_silk', [long_sound], 48000, ['-application', 'voip', '-b:a', '10k'])
    hybrid_celt = ogg_packets('switch_long.opus')
    silk = ogg_packets('switch_silk.opus')[2:]
    audio = hybrid_celt[2:]
    modes = ''.join(mode(p) for p in audio)
    h_to_c = modes.index('HC') + 1
    c_to_h = modes.index('CH', h_to_c) + 1
    kept = audio[h_to_c - 6:h_to_c + 6] + audio[c_to_h - 8:c_to_h - 2] + silk[100:106] + audio[c_to_h - 2:c_to_h + 6]
    granules, total = [0, 0], 0
    for p in kept:
        total += samples(p)
        granules.append(total)
    write_ogg('switching_mono.opus', hybrid_celt[:2] + kept, granules)
    os.remove('switch_long.opus')
    os.remove('switch_silk.opus')
    reference('switching_mono')
