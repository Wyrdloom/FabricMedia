#!/usr/bin/env python3
"""Makes MPEG-1 Layer I files (`.mp1`) with a small Layer I encoder of our own, as no encoder at hand writes Layer I,
and what ffmpeg's own decoder (its `mp1float`) makes of each (`.f32`). Run it from this folder: python3 make_layer1.py

The encoder writes the subband samples directly (ISO 11172-3 section 2.4.1.5: no analysis filterbank or
psychoacoustic model, which only an encoder needs): in each subband a slow tone of its own, at its own level, so every
scale factor, every allocation (2 to 15 bits a sample, and none), and in joint stereo the shared (intensity) subbands
above the bound, are used. The files are valid Layer I whatever their samples are; the decoders are then compared on
them."""
import math, subprocess

# Layer I bit rates (kb/s) and sample rates
BITRATES = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448]
RATES = {44100: 0, 48000: 1, 32000: 2}
MODES = {'stereo': 0, 'joint': 1, 'mono': 3}


class Bits:
    def __init__(self):
        self.bits = []

    def put(self, value, width):
        for k in range(width - 1, -1, -1):
            self.bits.append((value >> k) & 1)

    def bytes(self):
        out = bytearray()
        for k in range(0, len(self.bits), 8):
            byte = 0
            for b in self.bits[k:k + 8]:
                byte = byte << 1 | b
            out.append(byte << (8 - len(self.bits[k:k + 8])))
        return bytes(out)


def scalefactor_index(peak):
    """The smallest scale factor (2 * 2^(-k/3)) at least `peak`."""
    k = 62
    while k > 0 and 2.0 * 2 ** (-k / 3) < peak:
        k -= 1
    return k


def code(x, nb):
    """`x` (-1 to 1 of the scale factor) as an `nb`-bit code (ISO 11172-3 2.4.2.5: s = A x + B, MSB inverted; the
    all-ones code isn't used)."""
    levels = (1 << nb) - 1
    c = int(round((x + 1) / 2 * (levels - 1)))
    return max(0, min(levels - 1, c))


def frame(header, allocation, samples, channels, bound):
    """One Layer I frame: `allocation[ch][sb]` (0, or 2 to 15 bits a sample), `samples[ch][sb][s]` (12 a subband)."""
    bits = Bits()
    bits.put(header, 32)
    for sb in range(32):
        for ch in range(channels if sb < bound else 1):
            nb = allocation[ch][sb]
            bits.put(nb - 1 if nb else 0, 4)
    scalefactors = [[0] * 32 for _ in range(channels)]
    for sb in range(32):
        for ch in range(channels):
            nb = allocation[ch if sb < bound else 0][sb]
            if nb:
                k = scalefactor_index(max(abs(v) for v in samples[ch][sb]) or 1e-9)
                scalefactors[ch][sb] = k
                bits.put(k, 6)
    for s in range(12):
        for sb in range(32):
            for ch in range(channels if sb < bound else 1):
                nb = allocation[ch][sb]
                if nb:
                    scale = 2.0 * 2 ** (-scalefactors[ch][sb] / 3)
                    bits.put(code(samples[ch][sb][s] / scale, nb), nb)
    return bits


def frame_bits(allocation, channels, bound):
    """The bits a frame with `allocation` takes."""
    total = 32 + 4 * (bound * channels + 32 - bound)
    for sb in range(32):
        for ch in range(channels):
            nb = allocation[ch if sb < bound else 0][sb]
            total += 6 if nb else 0
            if nb and (sb < bound or ch == 0):
                total += 12 * nb
    return total


def fit(allocation, channels, bound, size):
    """Takes bits from the largest allocations (none below 2) until the frame fits in `size` bytes."""
    while frame_bits(allocation, channels, bound) > 8 * size:
        ch, sb = max(((c, b) for c in range(channels) for b in range(32) if allocation[c][b] > 2), key=lambda cb: allocation[cb[0]][cb[1]])
        allocation[ch][sb] -= 1
        if sb >= bound:
            for c in range(channels):
                allocation[c][sb] = allocation[ch][sb]


def make(name, rate, kbps, mode, frames, bound_ext=0):
    channels = 1 if mode == 'mono' else 2
    bound = 4 * bound_ext + 4 if mode == 'joint' else 32
    out = bytearray()
    each = 12 * kbps * 1000
    for f in range(frames):
        # Padded as an encoder pads: a slot more whenever the rate's fraction of a slot has added up to one
        padding = (each * (f + 1) // rate - each * f // rate) - each // rate
        size = (each // rate + padding) * 4
        header = (0xFFF << 20 | 1 << 19 | 3 << 17 | 1 << 16 | BITRATES.index(kbps) << 12 | RATES[rate] << 10 | padding << 9
                  | MODES[mode] << 6 | bound_ext << 4)
        allocation = [[0] * 32 for _ in range(channels)]
        samples = [[[0.0] * 12 for _ in range(32)] for _ in range(channels)]
        for ch in range(channels):
            for sb in range(32):
                # Fewer bits higher up, none above a cut that moves from frame to frame
                if sb >= 20 + (f * 3 + ch) % 9:
                    continue
                allocation[ch][sb] = max(2, 15 - (sb + f + ch) % 14)
                level = 0.25 * 0.8 ** sb * (0.5 + 0.5 * math.sin(0.3 * f + sb + ch))
                for s in range(12):
                    n = f * 12 + s
                    samples[ch][sb][s] = level * math.sin(2 * math.pi * (0.03 + 0.011 * sb + 0.007 * ch) * n + sb)
        for ch in range(1, channels):
            for sb in range(bound, 32):
                allocation[ch][sb] = allocation[0][sb]
        fit(allocation, channels, bound, size)
        bits = frame(header, allocation, samples, channels, bound)
        data = bits.bytes()
        assert len(data) <= size, (name, f, len(data), size)
        out += data + bytes(size - len(data))
    open(f'{name}.mp1', 'wb').write(bytes(out))
    subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', '-c:a', 'mp1float', '-i', f'{name}.mp1', '-f', 'f32le',
                    '-c:a', 'pcm_f32le', f'{name}.f32'], check=True)


if __name__ == '__main__':
    make('layer1_stereo48', 48000, 384, 'stereo', 20)
    # joint stereo, its subbands from 8 up shared (intensity), at 44.1 kHz with padded frames
    make('layer1_joint44', 44100, 320, 'joint', 20, bound_ext=1)
    make('layer1_mono32', 32000, 192, 'mono', 20)
