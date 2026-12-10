#!/usr/bin/env python3
"""Writes `src/celt/tables.rs` and `src/silk/tables.rs` from the RFC 6716 reference implementation's C source, so the
tables are exactly the reference's. Run it from this folder with the extracted reference's folder (the one holding
`celt/`, `silk/` and `src/`): python3 gen_tables.py path/to/opus-rfc6716"""
import os, re, sys

root = sys.argv[1]
sources = {}


def source(path):
    if path not in sources:
        text = open(os.path.join(root, path)).read()
        sources[path] = re.sub(r'/\*.*?\*/', '', text, flags=re.S)
    return sources[path]


def body(path, name, nth=0):
    """The text between the outer braces of the `nth` array called `name` in `path`."""
    src = source(path)
    matches = list(re.finditer(r'\b' + re.escape(name) + r'\s*(\[[^\]]*\]\s*)*=\s*\{', src))
    m = matches[nth]
    i = m.end()
    depth, j = 1, i
    while depth:
        c = src[j]
        if c == '{':
            depth += 1
        elif c == '}':
            depth -= 1
        j += 1
    return src[i:j - 1]


def values(path, name, nth=0, floats=False):
    """Every element of an array, nested braces flattened, each an integer expression or a float literal."""
    text = body(path, name, nth).replace('{', ' ').replace('}', ' ')
    out = []
    for item in text.split(','):
        item = item.strip()
        if not item:
            continue
        if floats:
            item = item.rstrip('fF')
            float(item)
            out.append(item if ('.' in item or 'e' in item) else item + '.0')
        else:
            if not re.fullmatch(r'[-+0-9 ()*/]+', item):
                raise SystemExit(f'{name}: {item!r} is not a number')
            out.append(str(int(eval(item))))
    return out


lines = []


def emit(rust, ty, vals, per=16):
    rows = [', '.join(vals[k:k + per]) for k in range(0, len(vals), per)]
    lines.append(f'pub const {rust}: [{ty}; {len(vals)}] = [\n    ' + ',\n    '.join(rows) + ',\n];\n')


def emit2(rust, ty, vals, width):
    if len(vals) % width:
        raise SystemExit(f'{rust}: {len(vals)} values is not a whole number of rows of {width}')
    rows = ['[' + ', '.join(vals[k:k + width]) + ']' for k in range(0, len(vals), width)]
    lines.append(f'pub const {rust}: [[{ty}; {width}]; {len(rows)}] = [\n    ' + ',\n    '.join(rows) + ',\n];\n')


def header(what):
    lines.clear()
    lines.append(f'// {what} from the RFC 6716 reference implementation of Opus (BSD-3-Clause, see LICENSE-OPUS), written by')
    lines.append('// `gen_tables.py` from its source. Don\'t edit them by hand: run the script again.')
    lines.append('#![allow(clippy::unreadable_literal, clippy::excessive_precision, clippy::approx_constant, dead_code)]')
    lines.append('')


def write(path):
    with open(path, 'w') as f:
        f.write('\n'.join(lines))


# CELT: the 48 kHz, 960-sample mode every Opus stream uses, and the coarse energy model
header('CELT\'s tables')
modes = 'celt/static_modes_float.h'
emit('EBANDS', 'i16', values('celt/modes.c', 'eband5ms'))
emit2('BAND_ALLOCATION', 'u8', values('celt/modes.c', 'band_allocation'), 21)
emit('WINDOW', 'f32', values(modes, 'window120', floats=True), 8)
emit('LOG_N', 'i16', values(modes, 'logN400'))
emit('CACHE_INDEX', 'i16', values(modes, 'cache_index50'))
emit('CACHE_BITS', 'u8', values(modes, 'cache_bits50'))
emit('CACHE_CAPS', 'u8', values(modes, 'cache_caps50'))
twiddles = values(modes, 'fft_twiddles48000_960', floats=True)
emit2('FFT_TWIDDLES', 'f32', twiddles, 2)
for n in (480, 240, 120, 60):
    emit(f'FFT_BITREV{n}', 'u16', values(modes, f'fft_bitrev{n}'))
probs = values('celt/quant_bands.c', 'e_prob_model')
emit2('E_PROB_MODEL', 'u8', probs, 42)
# (the second eMeans is the float build's)
emit('E_MEANS', 'f32', values('celt/quant_bands.c', 'eMeans', nth=1, floats=True), 8)
write('src/celt/tables.rs')

# SILK
header('SILK\'s tables')
emit2('GAIN_ICDF', 'u8', values('silk/tables_gain.c', 'silk_gain_iCDF'), 8)
emit('DELTA_GAIN_ICDF', 'u8', values('silk/tables_gain.c', 'silk_delta_gain_iCDF'))
ltp = 'silk/tables_LTP.c'
emit('LTP_PER_INDEX_ICDF', 'u8', values(ltp, 'silk_LTP_per_index_iCDF'))
for k in range(3):
    emit(f'LTP_GAIN_ICDF_{k}', 'u8', values(ltp, f'silk_LTP_gain_iCDF_{k}'))
    emit2(f'LTP_GAIN_VQ_{k}', 'i8', values(ltp, f'silk_LTP_gain_vq_{k}'), 5)
for suffix, path in (('NB_MB', 'silk/tables_NLSF_CB_NB_MB.c'), ('WB', 'silk/tables_NLSF_CB_WB.c')):
    emit(f'NLSF_CB1_{suffix}_Q8', 'u8', values(path, f'silk_NLSF_CB1_{suffix}_Q8'))
    emit(f'NLSF_CB1_ICDF_{suffix}', 'u8', values(path, f'silk_NLSF_CB1_iCDF_{suffix}'))
    emit(f'NLSF_CB2_SELECT_{suffix}', 'u8', values(path, f'silk_NLSF_CB2_SELECT_{suffix}'))
    emit(f'NLSF_CB2_ICDF_{suffix}', 'u8', values(path, f'silk_NLSF_CB2_iCDF_{suffix}'))
    emit(f'NLSF_PRED_{suffix}_Q8', 'u8', values(path, f'silk_NLSF_PRED_{suffix}_Q8'))
    emit(f'NLSF_DELTA_MIN_{suffix}_Q15', 'i16', values(path, f'silk_NLSF_DELTA_MIN_{suffix}_Q15'))
lag = 'silk/tables_pitch_lag.c'
emit('PITCH_LAG_ICDF', 'u8', values(lag, 'silk_pitch_lag_iCDF'))
emit('PITCH_DELTA_ICDF', 'u8', values(lag, 'silk_pitch_delta_iCDF'))
emit('PITCH_CONTOUR_ICDF', 'u8', values(lag, 'silk_pitch_contour_iCDF'))
emit('PITCH_CONTOUR_NB_ICDF', 'u8', values(lag, 'silk_pitch_contour_NB_iCDF'))
emit('PITCH_CONTOUR_10_MS_ICDF', 'u8', values(lag, 'silk_pitch_contour_10_ms_iCDF'))
emit('PITCH_CONTOUR_10_MS_NB_ICDF', 'u8', values(lag, 'silk_pitch_contour_10_ms_NB_iCDF'))
pulses = 'silk/tables_pulses_per_block.c'
emit2('PULSES_PER_BLOCK_ICDF', 'u8', values(pulses, 'silk_pulses_per_block_iCDF'), 18)
emit2('RATE_LEVELS_ICDF', 'u8', values(pulses, 'silk_rate_levels_iCDF'), 9)
for k in range(4):
    emit(f'SHELL_CODE_TABLE{k}', 'u8', values(pulses, f'silk_shell_code_table{k}'))
emit('SHELL_CODE_TABLE_OFFSETS', 'u8', values(pulses, 'silk_shell_code_table_offsets'))
emit('SIGN_ICDF', 'u8', values(pulses, 'silk_sign_iCDF'))
other = 'silk/tables_other.c'
emit('STEREO_PRED_QUANT_Q13', 'i16', values(other, 'silk_stereo_pred_quant_Q13'))
emit('STEREO_PRED_JOINT_ICDF', 'u8', values(other, 'silk_stereo_pred_joint_iCDF'))
for name, rust in (('silk_stereo_only_code_mid_iCDF', 'STEREO_ONLY_CODE_MID_ICDF'), ('silk_LBRR_flags_2_iCDF', 'LBRR_FLAGS_2_ICDF'),
                   ('silk_LBRR_flags_3_iCDF', 'LBRR_FLAGS_3_ICDF'), ('silk_lsb_iCDF', 'LSB_ICDF'), ('silk_LTPscale_iCDF', 'LTP_SCALE_ICDF'),
                   ('silk_type_offset_VAD_iCDF', 'TYPE_OFFSET_VAD_ICDF'), ('silk_type_offset_no_VAD_iCDF', 'TYPE_OFFSET_NO_VAD_ICDF'),
                   ('silk_NLSF_interpolation_factor_iCDF', 'NLSF_INTERPOLATION_FACTOR_ICDF'), ('silk_uniform3_iCDF', 'UNIFORM3_ICDF'),
                   ('silk_uniform4_iCDF', 'UNIFORM4_ICDF'), ('silk_uniform5_iCDF', 'UNIFORM5_ICDF'), ('silk_uniform6_iCDF', 'UNIFORM6_ICDF'),
                   ('silk_uniform8_iCDF', 'UNIFORM8_ICDF'), ('silk_NLSF_EXT_iCDF', 'NLSF_EXT_ICDF')):
    emit(rust, 'u8', values(other, name))
emit('LTP_SCALES_TABLE_Q14', 'i16', values(other, 'silk_LTPScales_table_Q14'))
pe = 'silk/pitch_est_tables.c'
emit2('CB_LAGS_STAGE2', 'i8', values(pe, 'silk_CB_lags_stage2'), 11)
emit2('CB_LAGS_STAGE3', 'i8', values(pe, 'silk_CB_lags_stage3'), 34)
emit2('CB_LAGS_STAGE2_10_MS', 'i8', values(pe, 'silk_CB_lags_stage2_10_ms'), 3)
emit2('CB_LAGS_STAGE3_10_MS', 'i8', values(pe, 'silk_CB_lags_stage3_10_ms'), 12)
emit('LSF_COS_TAB_Q12', 'i16', values('silk/table_LSF_cos.c', 'silk_LSFCosTab_FIX_Q12'))
rom = 'silk/resampler_rom.c'
emit('RESAMPLER_UP2_HQ_0', 'i16', values(rom, 'silk_resampler_up2_hq_0'))
emit('RESAMPLER_UP2_HQ_1', 'i16', values(rom, 'silk_resampler_up2_hq_1'))
emit2('RESAMPLER_FRAC_FIR_12', 'i16', values(rom, 'silk_resampler_frac_FIR_12'), 4)
emit('RESAMPLER_3_4_COEFS', 'i16', values(rom, 'silk_Resampler_3_4_COEFS'))
emit('RESAMPLER_2_3_COEFS', 'i16', values(rom, 'silk_Resampler_2_3_COEFS'))
emit('RESAMPLER_1_2_COEFS', 'i16', values(rom, 'silk_Resampler_1_2_COEFS'))
write('src/silk/tables.rs')
