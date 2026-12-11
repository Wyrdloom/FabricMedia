#!/usr/bin/env python3
"""Makes the test files for decoding at rates other than 48 kHz and for forward error correction (FEC), with libopus
itself (loaded with ctypes: `libopus.so.0`, as installed with the system's opus package). Run it from this folder, after
make.py: python3 make_rates_fec.py

- `<name>.<rate>.f32`: what libopus's decoder makes of each packet of `<name>.opus` (one of make.py's files) when made
  for `rate` (8, 12, 16 or 24 kHz): 32-bit floats, interleaved, every packet's samples one after another (no pre-skip
  or end trimming, which belong to 48 kHz).
- `<name>.mono.f32`: the same, at 48 kHz, of a stereo file decoded by a mono decoder (one channel), which mixes it down
  and so never inverts a band's side.
- `fec_<name>.opus`: made-up voiced sound (no pauses, so SILK codes an LBRR copy of every frame) encoded by libopus as
  VoIP with in-band FEC on and 20% loss expected, as an Ogg stream, one packet per page.
- `fec_<name>.lost`: the packets taken as lost (their numbers among the audio packets, one per line): every fifth or
  so, none at the ends and never two running, each one whose next packet has a copy of every SILK frame of it, in
  every channel (its LBRR flags, read by `lbrr_flags`, all set: the encoder leaves a copy out now and then, and a frame
  with none is concealed, which libopus does its own way), checked too by decoding it from that packet giving
  something other than concealing it.
- `fec_<name>.<rate>.f32`: what libopus's decoder makes of it at `rate` with those packets lost: each lost packet
  decoded from the next packet's FEC data (`opus_decode_float` with `decode_fec` 1, the lost packet's length), then the
  next packet as usual. (At a rate below 48 kHz, to keep the files small.)"""
import ctypes, math, os, struct, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from make import ogg_packets, samples, write_ogg  # noqa: E402

opus = ctypes.CDLL('libopus.so.0')
opus.opus_encoder_create.restype = ctypes.c_void_p
opus.opus_decoder_create.restype = ctypes.c_void_p
opus.opus_encode.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_int16), ctypes.c_int, ctypes.c_char_p, ctypes.c_int32]
opus.opus_decode_float.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int32, ctypes.POINTER(ctypes.c_float), ctypes.c_int, ctypes.c_int]
opus.opus_encoder_ctl.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
APPLICATION_VOIP = 2048
SET_BITRATE = 4002
SET_INBAND_FEC = 4012
SET_PACKET_LOSS_PERC = 4014
SET_FORCE_MODE = 11002
MODE_SILK_ONLY, MODE_HYBRID = 1000, 1001
MAX_FRAME = 5760


def decoder(rate, channels):
    err = ctypes.c_int()
    d = opus.opus_decoder_create(rate, channels, ctypes.byref(err))
    assert err.value == 0, err.value
    return d


def decode(d, packet, channels, frame_size=MAX_FRAME, fec=0):
    """One packet (or None: lost) decoded, as floats."""
    pcm = (ctypes.c_float * (MAX_FRAME * channels))()
    data, size = (packet, len(packet)) if packet is not None else (None, 0)
    n = opus.opus_decode_float(d, data, size, pcm, frame_size, fec)
    assert n > 0, n
    return list(pcm[:n * channels])


def write_f32(path, values):
    open(path, 'wb').write(struct.pack(f'<{len(values)}f', *values))


def channels_of(head):
    return head[9]


def rates():
    """Each file of make.py at the rates that take its SILK through every way of resampling (copy, twice, up by the
    FIR, down by 3/4, 2/3 and 1/2) and its CELT through every downsampling."""
    for name, rate_list in [('silk_nb_mono', [8000, 12000, 16000, 24000]), ('silk_mb_mono_10ms', [8000, 12000, 16000, 24000]),
                            ('silk_stereo_60ms', [8000, 12000, 16000, 24000]), ('hybrid_stereo', [8000, 24000]),
                            ('celt_stereo', [12000, 24000]), ('celt_mono_2_5ms', [8000]), ('switching_mono', [16000])]:
        packets = ogg_packets(f'{name}.opus')
        ch = channels_of(packets[0])
        for rate in rate_list:
            d = decoder(rate, ch)
            out = []
            for p in packets[2:]:
                out += decode(d, p, ch)
            write_f32(f'{name}.{rate}.f32', out)


def mono():
    """The stereo CELT and hybrid files decoded to one channel."""
    for name in ['celt_stereo', 'hybrid_stereo']:
        d = decoder(48000, 1)
        out = []
        for p in ogg_packets(f'{name}.opus')[2:]:
            out += decode(d, p, 1)
        write_f32(f'{name}.mono.f32', out)


def voiced(t, rate, pitch=140):
    """A voice that never pauses: a pulse train at a gliding pitch through two resonances, with a little breath."""
    out, phase, state = [], 0.0, [0.0] * 4
    seed = 12345
    for n in range(int(t * rate)):
        s = n / rate
        phase += (pitch + 30 * math.sin(2 * math.pi * 1.7 * s)) / rate
        pulse = 1.0 if phase >= 1.0 else 0.0
        phase -= math.floor(phase)
        seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
        y = pulse + (seed / 0x7FFFFFFF - 0.5) * 0.02
        for k, (f, r) in enumerate(((650 + 150 * math.sin(2 * math.pi * 0.9 * s), 0.97), (1900, 0.95))):
            a1 = 2 * r * math.cos(2 * math.pi * f / rate)
            v = y + a1 * state[2 * k] - r * r * state[2 * k + 1]
            state[2 * k + 1] = state[2 * k]
            state[2 * k] = v
            y = v * (1 - r)
        out.append(y)
    peak = max(abs(v) for v in out) or 1.0
    return [0.5 * v / peak for v in out]


def encode(channels, rate, frame_ms, bitrate, mode):
    """Interleaved samples encoded with FEC on: the packets, and the encoder's lookahead (the pre-skip)."""
    err = ctypes.c_int()
    e = opus.opus_encoder_create(rate, len(channels), APPLICATION_VOIP, ctypes.byref(err))
    assert err.value == 0
    for request, value in ((SET_BITRATE, bitrate), (SET_INBAND_FEC, 1), (SET_PACKET_LOSS_PERC, 20), (SET_FORCE_MODE, mode)):
        assert opus.opus_encoder_ctl(e, request, value) == 0, request
    lookahead = ctypes.c_int32()
    opus.opus_encoder_ctl.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_int32)]
    assert opus.opus_encoder_ctl(e, 4027, ctypes.byref(lookahead)) == 0
    opus.opus_encoder_ctl.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
    frame = rate * frame_ms // 1000
    pcm = [int(max(-1, min(1, v)) * 32767) for f in zip(*channels) for v in f]
    packets = []
    for at in range(0, len(channels[0]) - frame + 1, frame):
        chunk = (ctypes.c_int16 * (frame * len(channels)))(*pcm[at * len(channels):(at + frame) * len(channels)])
        buf = ctypes.create_string_buffer(1500)
        n = opus.opus_encode(e, chunk, frame, buf, 1500)
        assert n > 0, n
        packets.append(buf.raw[:n])
    return packets, lookahead.value * 48000 // rate


class RangeDecoder:
    """Opus's range decoder (RFC 6716 section 4.1), as far as reading SILK's first flags needs."""

    def __init__(self, data):
        self.data, self.at = data, 0
        self.rem = self.byte()
        self.rng, self.val = 128, 127 - (self.rem >> 1)
        self.normalize()

    def byte(self):
        b = self.data[self.at] if self.at < len(self.data) else 0
        self.at += 1
        return b

    def normalize(self):
        while self.rng <= 1 << 23:
            self.rng <<= 8
            sym = self.rem
            self.rem = self.byte()
            sym = ((sym << 8) | self.rem) >> 1
            self.val = ((self.val << 8) + (255 & ~sym)) & 0x7FFFFFFF

    def bit_logp(self, logp):
        s = self.rng >> logp
        bit = self.val < s
        if bit:
            self.rng = s
        else:
            self.val -= s
            self.rng -= s
        self.normalize()
        return bit

    def icdf(self, table, ftb):
        s, k = self.rng, -1
        r = s >> ftb
        while True:
            t = s
            k += 1
            s = r * table[k]
            if self.val >= s:
                break
        self.val -= s
        self.rng = t - s
        self.normalize()
        return k


def lbrr_flags(packet):
    """For each channel of a SILK or hybrid packet with one Opus frame (code 0), which of its SILK frames have an LBRR
    copy of the frame before them in the packet before."""
    assert packet[0] & 3 == 0
    channels = 2 if packet[0] & 4 else 1
    frames = {480: 1, 960: 1, 1920: 2, 2880: 3}[samples(packet)]
    dec = RangeDecoder(packet[1:])
    any_lbrr = []
    for _ in range(channels):
        for _ in range(frames):
            dec.bit_logp(1)
        any_lbrr.append(dec.bit_logp(1))
    flags = []
    for c in range(channels):
        if not any_lbrr[c]:
            flags.append([False] * frames)
        elif frames == 1:
            flags.append([True])
        else:
            symbol = dec.icdf([203, 150, 0] if frames == 2 else [215, 195, 166, 125, 110, 82, 0], 8) + 1
            flags.append([bool(symbol >> i & 1) for i in range(frames)])
    return flags


def fec(name, channels, rate, frame_ms, bitrate, mode, out_rate):
    packets, pre_skip = encode(channels, rate, frame_ms, bitrate, mode)
    ch = len(channels)
    head = b'OpusHead' + bytes([1, ch]) + pre_skip.to_bytes(2, 'little') + rate.to_bytes(4, 'little') + bytes(3)
    tags = b'OpusTags' + (4).to_bytes(4, 'little') + b'test' + bytes(4)
    granules, total = [0, 0], 0
    for p in packets:
        total += samples(p)
        granules.append(total)
    write_ogg(f'fec_{name}.opus', [head, tags] + packets, granules)

    def run(gone, conceal_at=None):
        d = decoder(out_rate, ch)
        out = []
        for i, p in enumerate(packets):
            if i in gone:
                continue
            if i - 1 in gone:
                size = samples(packets[i - 1]) * out_rate // 48000
                out += decode(d, None, ch, size) if i - 1 == conceal_at else decode(d, p, ch, size, fec=1)
            out += decode(d, p, ch)
        return out

    gone = set()
    i = 3
    while i < len(packets) - 1:
        if all(all(f) for f in lbrr_flags(packets[i + 1])):
            assert run(gone | {i}) != run(gone | {i}, conceal_at=i), f'{name}: packet {i + 1} says it has FEC data, but none decodes'
            gone.add(i)
            i += 5
        else:
            i += 1
    assert len(gone) >= 4, f'{name}: only {len(gone)} packets have FEC data for the one before'
    open(f'fec_{name}.lost', 'w').write(''.join(f'{i}\n' for i in sorted(gone)))
    write_f32(f'fec_{name}.{out_rate}.f32', run(gone))


if __name__ == '__main__':
    rates()
    mono()
    # SILK wideband mono, 20 ms
    fec('silk_mono', [voiced(1.0, 16000)], 16000, 20, 32000, MODE_SILK_ONLY, 16000)
    # SILK wideband stereo, 40 ms: two SILK frames in a packet, an LBRR copy of each, mid and side
    fec('silk_stereo_40ms', [voiced(1.6, 16000), voiced(1.6, 16000, 190)], 16000, 40, 40000, MODE_SILK_ONLY, 12000)
    # Hybrid mono, 20 ms, decoded at 24 kHz: the copy is SILK's band (to 8 kHz), CELT's (8 to 12 kHz here) concealed
    fec('hybrid_mono', [voiced(1.0, 48000)], 48000, 20, 40000, MODE_HYBRID, 24000)
