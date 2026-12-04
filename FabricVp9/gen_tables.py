#!/usr/bin/env python3
"""Writes src/tables.rs from the VP9 Bitstream & Decoding Process Specification (v0.6, its PDF as text from
`pdftotext -layout`), so the probability, scan, quantizer, filter and lookup tables are exactly the specification's.
libvpx's vp9_scan.c and vp9_entropy.c are read too, only to check that the scan neighbours worked out by the
specification's rule and the Pareto table filled in from its half table agree with libvpx's own. Run it from this
folder:

python3 gen_tables.py spec.txt vp9_scan.c vp9_entropy.c src/tables.rs"""
import re, sys

spec_path, scan_c, entropy_c, out_path = sys.argv[1:5]
lines = []
for l in open(spec_path).read().split('\n'):
    # Page headers and footers aren't part of the text
    if 'Copyright © 2016 Google' in l or 'VP9 Bitstream & Decoding Process Specification - v0.6' in l:
        continue
    lines.append(l.replace('\x0c', ''))
text = '\n'.join(lines)
start = text.index('6     Bitstream syntax')
src = text[start:]
src = re.sub(r'/\*.*?\*/', '', src, flags=re.S)
src = re.sub(r'//[^\n]*', '', src)

ENUMS = {'BLOCK_INVALID': 14, 'NONE': -1}
for i, n in enumerate(['BLOCK_4X4', 'BLOCK_4X8', 'BLOCK_8X4', 'BLOCK_8X8', 'BLOCK_8X16', 'BLOCK_16X8', 'BLOCK_16X16',
                       'BLOCK_16X32', 'BLOCK_32X16', 'BLOCK_32X32', 'BLOCK_32X64', 'BLOCK_64X32', 'BLOCK_64X64']):
    ENUMS[n] = i
for group in (['TX_4X4', 'TX_8X8', 'TX_16X16', 'TX_32X32'], ['DCT_DCT', 'ADST_DCT', 'DCT_ADST', 'ADST_ADST'],
              ['PARTITION_NONE', 'PARTITION_HORZ', 'PARTITION_VERT', 'PARTITION_SPLIT'],
              ['DC_PRED', 'V_PRED', 'H_PRED', 'D45_PRED', 'D135_PRED', 'D117_PRED', 'D153_PRED', 'D207_PRED',
               'D63_PRED', 'TM_PRED', 'NEARESTMV', 'NEARMV', 'ZEROMV', 'NEWMV'],
              ['MV_JOINT_ZERO', 'MV_JOINT_HNZVZ', 'MV_JOINT_HZVNZ', 'MV_JOINT_HNZVNZ'],
              ['MV_CLASS_%d' % i for i in range(11)],
              ['ZERO_TOKEN', 'ONE_TOKEN', 'TWO_TOKEN', 'THREE_TOKEN', 'FOUR_TOKEN', 'DCT_VAL_CATEGORY1',
               'DCT_VAL_CATEGORY2', 'DCT_VAL_CATEGORY3', 'DCT_VAL_CATEGORY4', 'DCT_VAL_CATEGORY5',
               'DCT_VAL_CATEGORY6'],
              ['EIGHTTAP', 'EIGHTTAP_SMOOTH', 'EIGHTTAP_SHARP', 'BILINEAR'],
              ['BOTH_ZERO', 'ZERO_PLUS_PREDICTED', 'BOTH_PREDICTED', 'NEW_PLUS_NON_INTRA', 'BOTH_NEW',
               'INTRA_PLUS_NON_INTRA', 'BOTH_INTRA']):
    for i, n in enumerate(group):
        ENUMS[n] = i
ENUMS['INVALID_CASE'] = 9

def body(name, text=src):
    m = re.search(r'\b' + re.escape(name) + r'\s*(\[[^\]]*\]\s*)+\)?\s*=\s*\{', text)
    if not m:
        raise SystemExit(f'{name} not found')
    i = m.end(); depth = 1; j = i
    while depth:
        c = text[j]
        if c == '{': depth += 1
        elif c == '}': depth -= 1
        j += 1
    return text[i:j - 1]

def nums(name, text=src):
    """The table's values in order, enum names as their values, each entry a small expression such as
    -(ZEROMV - NEARESTMV)."""
    b = re.sub(r'[{}]', ',', body(name, text))
    b = re.sub(r'\b[A-Z][A-Z0-9_]*\b', lambda m: str(ENUMS[m.group(0)]), b)
    out = []
    for item in b.split(','):
        item = item.strip()
        if not item:
            continue
        if not re.fullmatch(r'[-+() 0-9]+', item):
            raise SystemExit(f'{name}: unexpected entry {item!r}')
        out.append(int(eval(item)))
    return out

def shape(vals, dims, depth=0):
    if len(dims) == 1:
        assert len(vals) == dims[0], (len(vals), dims)
        return '[' + ', '.join(str(v) for v in vals) + ']'
    n = len(vals) // dims[0]
    assert n * dims[0] == len(vals), (len(vals), dims)
    pad = '    ' * (depth + 1)
    inner = ',\n'.join(pad + shape(vals[k * n:(k + 1) * n], dims[1:], depth + 1) for k in range(dims[0]))
    return '[\n' + inner + ',\n' + '    ' * depth + ']'

out = ['// Tables from the VP9 Bitstream & Decoding Process Specification (v0.6), written by `gen_tables.py` from its',
       '// text. Don\'t change them by hand.', '']

def emit(rust, ty, vals, dims, doc, alias=None):
    t = ty
    for d in reversed(dims):
        t = f'[{t}; {d}]'
    out.append(f'/// {doc}')
    out.append(f'#[rustfmt::skip]\npub const {rust}: {alias or t} = {shape(vals, dims)};\n')

# Scans, and the two neighbours of each position whose tokens give its context (section 9.3.2, more_coefs)
SCANS = [('DEFAULT_SCAN_4X4', 'default_scan_4x4', 4, 0), ('COL_SCAN_4X4', 'col_scan_4x4', 4, 2),
         ('ROW_SCAN_4X4', 'row_scan_4x4', 4, 1), ('DEFAULT_SCAN_8X8', 'default_scan_8x8', 8, 0),
         ('COL_SCAN_8X8', 'col_scan_8x8', 8, 2), ('ROW_SCAN_8X8', 'row_scan_8x8', 8, 1),
         ('DEFAULT_SCAN_16X16', 'default_scan_16x16', 16, 0), ('COL_SCAN_16X16', 'col_scan_16x16', 16, 2),
         ('ROW_SCAN_16X16', 'row_scan_16x16', 16, 1), ('DEFAULT_SCAN_32X32', 'default_scan_32x32', 32, 0)]
libvpx_scan = re.sub(r'/\*.*?\*/', '', open(scan_c).read(), flags=re.S)
libvpx_scan = re.sub(r'//[^\n]*', '', libvpx_scan)
for rust, name, n, tx_type in SCANS:
    scan = nums(name)
    assert sorted(scan) == list(range(n * n)), name
    if scan != nums(name, libvpx_scan):
        raise SystemExit(f'{name} differs from libvpx')
    emit(rust, 'u16', scan, [n * n], f'The order coefficients are read in, {n}x{n} (`{name}`).')
    # The specification's rule: above and left, or the one before in the direction the transform's ADST runs
    nb = [0, 0]
    for c in range(1, n * n):
        pos = scan[c]; i, j = divmod(pos, n)
        if i > 0 and j > 0:
            a, a2 = (i - 1) * n + j, i * n + j - 1
            nb += [a, a] if tx_type == 2 else [a2, a2] if tx_type == 1 else [a, a2]
        elif i > 0:
            nb += [(i - 1) * n + j] * 2
        else:
            nb += [i * n + j - 1] * 2
    lib = nums(name + '_neighbors', libvpx_scan)[:2 * n * n]
    if nb != lib:
        raise SystemExit(f'{name}: the neighbour rule differs from libvpx')
    emit(rust.replace('SCAN', 'NEIGHBORS'), 'u16', nb, [n * n, 2],
         f'The two earlier positions whose tokens give each coefficient\'s context, in `{name}` order.')

# Block sizes and other conversions (section 10.2, and those in the syntax)
for rust, name in [('B_WIDTH_LOG2', 'b_width_log2_lookup'), ('B_HEIGHT_LOG2', 'b_height_log2_lookup'),
                   ('NUM_4X4_WIDE', 'num_4x4_blocks_wide_lookup'), ('NUM_4X4_HIGH', 'num_4x4_blocks_high_lookup'),
                   ('MI_WIDTH_LOG2', 'mi_width_log2_lookup'),
                   ('NUM_8X8_WIDE', 'num_8x8_blocks_wide_lookup'), ('NUM_8X8_HIGH', 'num_8x8_blocks_high_lookup'),
                   ('SIZE_GROUP', 'size_group_lookup'), ('MAX_TX_SIZE', 'max_txsize_lookup')]:
    emit(rust, 'u8', nums(name), [13], f'By block size (`{name}`).')
emit('TX_MODE_TO_BIGGEST_TX_SIZE', 'u8', nums('tx_mode_to_biggest_tx_size'), [5], 'The largest transform each transform mode allows.')
emit('SUBSIZE', 'u8', nums('subsize_lookup'), [4, 13], 'The size of the blocks a partition makes, by partition and block size (14 for none).')
emit('SS_SIZE', 'u8', nums('ss_size_lookup'), [13, 2, 2], 'A block\'s size in a plane, by block size and subsampling across and down (14 for none).')
emit('COEFBAND_4X4', 'u8', nums('coefband_4x4'), [16], 'Each 4x4 coefficient\'s probability band, in scan order.')
emit('COEFBAND_8X8_PLUS', 'u8', nums('coefband_8x8plus'), [1024], 'Each larger transform\'s coefficient bands, in scan order.')
emit('MODE_TO_TX_TYPE', 'u8', nums('mode2txfm_map'), [14], 'The transform type each prediction mode uses.')
emit('LITERAL_TO_FILTER', 'u8', nums('literal_to_type'), [4], 'The interpolation filter each frame header value names.')
emit('SEGMENTATION_FEATURE_BITS', 'u8', nums('segmentation_feature_bits'), [4], 'How many bits each segment feature\'s value has.')
emit('SEGMENTATION_FEATURE_SIGNED', 'u8', nums('segmentation_feature_signed'), [4], 'Whether each segment feature\'s value has a sign.')
emit('INV_MAP_TABLE', 'u8', nums('inv_map_table'), [255], 'Probability changes as sent, to what they change by (`inv_map_table`).')

# Motion vector prediction
emit('MV_REF_BLOCKS', 'i8', nums('mv_ref_blocks'), [13, 8, 2], 'Where to look for candidate motion vectors (rows, then columns), by block size.')
emit('MODE_2_COUNTER', 'u8', nums('mode_2_counter'), [14], 'How much each neighbour\'s mode adds to the inter mode context\'s counter.')
emit('COUNTER_TO_CONTEXT', 'u8', nums('counter_to_context'), [19], 'The inter mode context for each counter.')
emit('IDX_N_COLUMN_TO_SUBBLOCK', 'u8', nums('idx_n_column_to_subblock'), [4, 2], 'Which sub-block\'s motion vector a neighbour gives a sub-block.')

# Tokens
rows = [[int(v) for v in re.findall(r'[0-9]+', r)] for r in re.findall(r'\{([^{}]*)\}', body('cat_probs'))]
rows = [r + [0] * (14 - len(r)) for r in rows]
emit('CAT_PROBS', 'u8', sum(rows, []), [7, 14], 'The probabilities of each category\'s extra bits, most significant first.')
pareto = nums('pareto_table')
full = []
for p in range(1, 256):
    x = (p - 1) // 2
    for node in range(8):
        a = pareto[x * 8 + node]
        full.append(a if p & 1 else (a + pareto[(x + 1) * 8 + node]) >> 1)
libvpx_entropy = re.sub(r'/\*.*?\*/', '', open(entropy_c).read(), flags=re.S)
libvpx_entropy = re.sub(r'//[^\n]*', '', libvpx_entropy)
if full != nums('vp9_pareto8_full', libvpx_entropy):
    raise SystemExit('the Pareto table differs from libvpx')
emit('PARETO', 'u8', full, [255, 8], 'The probabilities of the token tree\'s nodes after the second, by that node\'s probability less one.')

# Probabilities: those of intra frames, and the defaults
emit('KF_PARTITION_PROBS', 'u8', nums('kf_partition_probs'), [16, 3], 'Partition probabilities in intra frames, by context.')
emit('KF_Y_MODE_PROBS', 'u8', nums('kf_y_mode_probs'), [10, 10, 9], 'Intra frames\' luma mode probabilities, by the modes above and left.')
emit('KF_UV_MODE_PROBS', 'u8', nums('kf_uv_mode_probs'), [10, 9], 'Intra frames\' chroma mode probabilities, by the luma mode.')
DEFAULTS = [('PARTITION', 'partition_probs', [16, 3]), ('Y_MODE', 'y_mode_probs', [4, 9]),
            ('UV_MODE', 'uv_mode_probs', [10, 9]), ('SKIP', 'skip_prob', [3]), ('IS_INTER', 'is_inter_prob', [4]),
            ('COMP_MODE', 'comp_mode_prob', [5]), ('COMP_REF', 'comp_ref_prob', [5]),
            ('SINGLE_REF', 'single_ref_prob', [5, 2]), ('MV_SIGN', 'mv_sign_prob', [2]),
            ('MV_BITS', 'mv_bits_prob', [2, 10]), ('MV_CLASS0_BIT', 'mv_class0_bit_prob', [2]),
            ('TX', 'tx_probs', [4, 2, 3]), ('INTER_MODE', 'inter_mode_probs', [7, 3]),
            ('INTERP_FILTER', 'interp_filter_probs', [4, 2]), ('MV_JOINT', 'mv_joint_probs', [3]),
            ('MV_CLASS', 'mv_class_probs', [2, 10]), ('MV_CLASS0_FR', 'mv_class0_fr_probs', [2, 2, 3]),
            ('MV_CLASS0_HP', 'mv_class0_hp_prob', [2]), ('MV_FR', 'mv_fr_probs', [2, 3]),
            ('MV_HP', 'mv_hp_prob', [2]), ('COEF', 'coef_probs', [4, 2, 2, 6, 6, 3])]
for rust, name, dims in DEFAULTS:
    # The coefficient probabilities' type is long enough to have a name of its own
    alias = 'crate::probs::CoefProbs' if rust == 'COEF' else None
    emit(f'DEFAULT_{rust}_PROBS', 'u8', nums('default_' + name), dims, f'Default `{name}`, as a key frame resets them.',
         alias)

# Trees: a positive entry is the next node, zero or less a leaf
for rust, name in [('PARTITION_TREE', 'partition_tree'), ('INTRA_MODE_TREE', 'intra_mode_tree'),
                   ('SEGMENT_TREE', 'segment_tree'), ('TX_SIZE_32_TREE', 'tx_size_32_tree'),
                   ('TX_SIZE_16_TREE', 'tx_size_16_tree'), ('TX_SIZE_8_TREE', 'tx_size_8_tree'),
                   ('INTER_MODE_TREE', 'inter_mode_tree'), ('INTERP_FILTER_TREE', 'interp_filter_tree'),
                   ('MV_JOINT_TREE', 'mv_joint_tree'), ('MV_CLASS_TREE', 'mv_class_tree'),
                   ('MV_FR_TREE', 'mv_fr_tree')]:
    v = nums(name)
    emit(rust, 'i8', v, [len(v)], f'A tree read with the bool decoder (`{name}`).')

# Quantizers, inverse transforms and filters
emit('DC_Q', 'i32', nums('dc_qlookup'), [3, 256], 'DC dequantization factors, by bit depth (8, 10 and 12) and quantizer index.')
emit('AC_Q', 'i32', nums('ac_qlookup'), [3, 256], 'AC dequantization factors, by bit depth (8, 10 and 12) and quantizer index.')
emit('COS64', 'i32', nums('cos64_lookup'), [33], 'round(16384 * cos(angle * pi / 64)) for angles 0 to 32.')
emit('SUBPEL_FILTERS', 'i32', nums('subpel_filters'), [4, 16, 8], 'Eight-tap filters by type (regular, smooth, sharp, bilinear) and sixteenth-pixel position.')
open(out_path, 'w').write('\n'.join(out))
