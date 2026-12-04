#!/usr/bin/env python3
"""Writes src/tables.rs from RFC 6386's reference decoder (section 20, "Attachment One"), so the probability, tree,
quantizer and filter tables are exactly the RFC's. Run it from this folder with the RFC's text:
python3 gen_tables.py rfc6386.txt src/tables.rs"""
import re, sys

text = open(sys.argv[1]).read().split('\n')
start = next(i for i, l in enumerate(text) if l.startswith('20.1.  bit_ops.h'))
end = next(i for i, l in enumerate(text) if l.startswith('20.25.  AUTHORS File'))
code = []
for l in text[start:end]:
    # The RFC's page breaks, footers and headers aren't part of the code
    if l.startswith('\x0c') or l.startswith('RFC 6386 ') or l.startswith('Bankoski, et al.'):
        continue
    code.append(l)
src = re.sub(r'/\*.*?\*/', '', '\n'.join(code), flags=re.S)
src = re.sub(r'//[^\n]*', '', src)

# The decoder's enums, by value
ENUMS = {}
for i, n in enumerate(['DC_PRED', 'V_PRED', 'H_PRED', 'TM_PRED', 'B_PRED', 'NEARESTMV', 'NEARMV', 'ZEROMV', 'NEWMV',
                       'SPLITMV']):
    ENUMS[n] = i
for i, n in enumerate(['B_DC_PRED', 'B_TM_PRED', 'B_VE_PRED', 'B_HE_PRED', 'B_LD_PRED', 'B_RD_PRED', 'B_VR_PRED',
                       'B_VL_PRED', 'B_HD_PRED', 'B_HU_PRED', 'LEFT4X4', 'ABOVE4X4', 'ZERO4X4', 'NEW4X4']):
    ENUMS[n] = i

def body(name):
    m = re.search(r'\b' + re.escape(name) + r'\s*(\[[^\]]*\]\s*)*=\s*\{', src)
    if not m:
        raise SystemExit(f'{name} not found')
    i = m.end(); depth = 1; j = i
    while depth:
        c = src[j]
        if c == '{': depth += 1
        elif c == '}': depth -= 1
        j += 1
    return src[i:j - 1]

def nums(name):
    b = body(name)
    b = re.sub(r'\b[A-Z][A-Z0-9_]*\b', lambda m: str(ENUMS[m.group(0)]), b)
    return [int(t) for t in re.findall(r'-?\s*[0-9]+', b.replace('- ', '-'))]

def shape(vals, dims, depth=0):
    if len(dims) == 1:
        assert len(vals) == dims[0], (len(vals), dims)
        return '[' + ', '.join(str(v) for v in vals) + ']'
    n = len(vals) // dims[0]
    assert n * dims[0] == len(vals), (len(vals), dims)
    pad = '    ' * (depth + 1)
    inner = ',\n'.join(pad + shape(vals[k * n:(k + 1) * n], dims[1:], depth + 1) for k in range(dims[0]))
    return '[\n' + inner + ',\n' + '    ' * depth + ']'

out = ['// Tables from RFC 6386\'s reference decoder (section 20; see LICENSE-VP8 and PATENTS-VP8), written by',
       '// `gen_tables.py` from the RFC\'s text. Don\'t change them by hand.', '']

def emit(rust, ty, vals, dims, doc):
    t = ty
    for d in reversed(dims):
        t = f'[{t}; {d}]'
    out.append(f'/// {doc}')
    out.append(f'#[rustfmt::skip]\npub const {rust}: {t} = {shape(vals, dims)};\n')

emit('COEFF_UPDATE_PROBS', 'u8', nums('k_coeff_entropy_update_probs'), [4, 8, 3, 11],
     'The chance that each coefficient probability is updated, by block type, band, context and node.')
emit('DEFAULT_COEFF_PROBS', 'u8', nums('k_default_coeff_probs'), [4, 8, 3, 11],
     'Coefficient probabilities as a key frame resets them.')
emit('MV_UPDATE_PROBS', 'u8', nums('k_mv_entropy_update_probs'), [2, 19],
     'The chance that each motion vector probability is updated (rows, then columns).')
emit('DEFAULT_MV_PROBS', 'u8', nums('k_default_mv_probs'), [2, 19], 'Motion vector probabilities as a key frame resets them.')
emit('DEFAULT_Y_MODE_PROBS', 'u8', nums('k_default_y_mode_probs'), [4], 'Inter frames\' luma mode probabilities, reset by key frames.')
emit('DEFAULT_UV_MODE_PROBS', 'u8', nums('k_default_uv_mode_probs'), [3], 'Inter frames\' chroma mode probabilities, reset by key frames.')
emit('KF_Y_MODE_PROBS', 'u8', nums('kf_y_mode_probs'), [4], 'Key frames\' luma mode probabilities.')
emit('KF_UV_MODE_PROBS', 'u8', nums('kf_uv_mode_probs'), [3], 'Key frames\' chroma mode probabilities.')
emit('KF_B_MODE_PROBS', 'u8', nums('kf_b_mode_probs'), [10, 10, 9],
     'Key frames\' subblock mode probabilities, by the mode above and the mode to the left.')
emit('B_MODE_PROBS', 'u8', nums('default_b_mode_probs'), [9], 'Inter frames\' subblock mode probabilities.')
emit('MV_COUNTS_TO_PROBS', 'u8', nums('mv_counts_to_probs'), [6, 4],
     'Inter mode probabilities from how often each nearby motion vector was seen.')
emit('SPLIT_MV_PROBS', 'u8', nums('split_mv_probs'), [3], 'Probabilities of how a split macroblock is divided.')
emit('SUBMV_REF_PROBS', 'u8', nums('submv_ref_probs2'), [5, 3], 'Split motion vector probabilities, by their neighbours.')
emit('MV_PARTITIONS', 'u8', nums('mv_partitions'), [4, 16], 'Which part each subblock is in, for each way of splitting.')
for rust, name in [('KF_Y_MODE_TREE', 'kf_y_mode_tree'), ('Y_MODE_TREE', 'y_mode_tree'),
                   ('UV_MODE_TREE', 'uv_mode_tree'), ('B_MODE_TREE', 'b_mode_tree'),
                   ('SMALL_MV_TREE', 'small_mv_tree'), ('MV_REF_TREE', 'mv_ref_tree'),
                   ('SUBMV_REF_TREE', 'submv_ref_tree'), ('SPLIT_MV_TREE', 'split_mv_tree')]:
    v = nums(name)
    emit(rust, 'i8', v, [len(v)], f'A tree read with the bool decoder: a positive entry is the next node, zero or less a leaf (`{name}`).')
emit('DC_Q', 'i32', nums('dc_q_lookup'), [128], 'DC dequantization factors, by quantizer index.')
emit('AC_Q', 'i32', nums('ac_q_lookup'), [128], 'AC dequantization factors, by quantizer index.')
emit('ZIGZAG', 'u8', nums('zigzag'), [16], 'Where each coefficient read goes in its 4x4 block.')
bands = [int(n) for n in re.findall(r'X\(([0-9]+)\)', body('bands_x'))]
emit('BANDS', 'u8', bands, [16], 'Each coefficient position\'s probability band.')
ex = nums('extrabits')
# {min_val, length, probs[12]} per token; the probabilities are by bit, least significant first
cats = []
for t in range(5, 11):
    row = ex[t * 14:(t + 1) * 14]
    cats.append((row[0], row[1] + 1, row[2:2 + row[1] + 1]))
for k, (base, n, probs) in enumerate(cats):
    emit(f'CAT{k + 1}_PROBS', 'u8', list(reversed(probs)), [n],
         f'Probabilities of the extra bits of category {k + 1} tokens (from {base}), most significant first.')
emit('SIXTAP_FILTERS', 'i32', nums('sixtap_filters'), [8, 6], 'Six-tap subpixel filters, by eighth-pixel position (version 0).')
emit('BILINEAR_FILTERS', 'i32', nums('bilinear_filters'), [8, 6], 'Bilinear subpixel filters as six taps (versions 1 to 3).')
open(sys.argv[2], 'w').write('\n'.join(out))
