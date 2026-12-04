#!/usr/bin/env python3
"""Writes src/tables.rs and src/default_cdfs.rs from the AV1 specification's text (the markdown source of the "AV1
Bitstream & Decoding Process Specification", github.com/AOMediaCodec/av1-spec), so the scan orders, filter taps,
quantizer lookups, quantizer matrices and default CDFs are exactly the specification's, never retyped. Run it from
this folder with the folder holding the specification's .md files:
python3 gen_tables.py path/to/av1-spec src/tables.rs src/default_cdfs.rs"""
import glob, os, re, sys

spec_dir, tables_out, cdfs_out = sys.argv[1], sys.argv[2], sys.argv[3]
text = ''
for name in sorted(glob.glob(os.path.join(spec_dir, '*.md'))):
    text += open(name, encoding='utf-8').read() + '\n'
# Markdown escapes, and the syntax tables' leading bars, aren't part of the code
text = text.replace('\\<', '<').replace('\\>', '>').replace('\\_', '_').replace('\\*', '*').replace('\\-', '-')
text = re.sub(r'/\*.*?\*/', ' ', text, flags=re.S)
text = re.sub(r'//[^\n]*', ' ', text)

# The specification's constants (section 3), by name
CONST = {}
for m in re.finditer(r'^\| `([A-Z_0-9]+)` *\| *([^|]+?) *\|', open(os.path.join(spec_dir, '03.symbols.md'),
                                                            encoding='utf-8').read(), re.M):
    CONST[m.group(1)] = m.group(2).replace('\\<', '<').replace('\\', '')

def enum(names, start=0):
    for i, n in enumerate(names):
        CONST[n] = str(start + i)

enum(['BLOCK_4X4', 'BLOCK_4X8', 'BLOCK_8X4', 'BLOCK_8X8', 'BLOCK_8X16', 'BLOCK_16X8', 'BLOCK_16X16', 'BLOCK_16X32',
      'BLOCK_32X16', 'BLOCK_32X32', 'BLOCK_32X64', 'BLOCK_64X32', 'BLOCK_64X64', 'BLOCK_64X128', 'BLOCK_128X64',
      'BLOCK_128X128', 'BLOCK_4X16', 'BLOCK_16X4', 'BLOCK_8X32', 'BLOCK_32X8', 'BLOCK_16X64', 'BLOCK_64X16'])
enum(['TX_4X4', 'TX_8X8', 'TX_16X16', 'TX_32X32', 'TX_64X64', 'TX_4X8', 'TX_8X4', 'TX_8X16', 'TX_16X8', 'TX_16X32',
      'TX_32X16', 'TX_32X64', 'TX_64X32', 'TX_4X16', 'TX_16X4', 'TX_8X32', 'TX_32X8', 'TX_16X64', 'TX_64X16'])
enum(['DC_PRED', 'V_PRED', 'H_PRED', 'D45_PRED', 'D135_PRED', 'D113_PRED', 'D157_PRED', 'D203_PRED', 'D67_PRED',
      'SMOOTH_PRED', 'SMOOTH_V_PRED', 'SMOOTH_H_PRED', 'PAETH_PRED', 'UV_CFL_PRED'])
enum(['WEDGE_HORIZONTAL', 'WEDGE_VERTICAL', 'WEDGE_OBLIQUE27', 'WEDGE_OBLIQUE63', 'WEDGE_OBLIQUE117',
      'WEDGE_OBLIQUE153'])
enum(['INTRA_FRAME', 'LAST_FRAME', 'LAST2_FRAME', 'LAST3_FRAME', 'GOLDEN_FRAME', 'BWDREF_FRAME', 'ALTREF2_FRAME',
      'ALTREF_FRAME'])
enum(['RESTORE_NONE', 'RESTORE_WIENER', 'RESTORE_SGRPROJ', 'RESTORE_SWITCHABLE'])

def value(expr):
    """Evaluates an expression of numbers and the specification's constants."""
    expr = expr.strip()
    for _ in range(8):
        expr = re.sub(r'[A-Z][A-Z_0-9]*', lambda m: '(' + CONST[m.group(0)] + ')', expr)
        if not re.search(r'[A-Z]', expr):
            break
    if not re.fullmatch(r'[0-9 ()+\-*/<>]*', expr):
        raise SystemExit(f'not a constant expression: {expr}')
    return eval(expr.replace('/', '//'), {'__builtins__': {}})

TOKEN = re.compile(r'\s*(<<|>>|[0-9]+|[A-Za-z_][A-Za-z_0-9]*|[-+*/(),{}])')

def body(name):
    """The numbers in a table, in order, and its dimensions."""
    m = re.search(r'\b' + re.escape(name) + r'\s*((?:\[[^\]]*\]\s*)+)=\s*\{', text)
    if not m:
        raise SystemExit(f'{name} not found')
    dims = [value(d) for d in re.findall(r'\[([^\]]*)\]', m.group(1))]
    i = m.end()
    depth = 1
    j = i
    while depth:
        c = text[j]
        if c == '{':
            depth += 1
        elif c == '}':
            depth -= 1
        j += 1
    src = text[i:j - 1]
    # Elements are split at commas and braces; two atoms side by side (a missing comma) are two elements
    elements, current = [], []
    atom = lambda t: re.fullmatch(r'[0-9A-Za-z_]+|\)', t) is not None
    pos = 0
    while pos < len(src):
        t = TOKEN.match(src, pos)
        if not t:
            if src[pos:].strip() == '':
                break
            raise SystemExit(f'{name}: cannot read {src[pos:pos + 20]!r}')
        tok = t.group(1)
        pos = t.end()
        if tok in ',{}':
            if current:
                elements.append(current)
            current = []
            continue
        if current and atom(current[-1]) and (atom(tok) or tok == '(') and tok != ')':
            elements.append(current)
            current = []
        current.append(tok)
    if current:
        elements.append(current)
    nums = [value(' '.join(e)) for e in elements]
    total = 1
    for d in dims:
        total *= d
    if len(nums) != total:
        raise SystemExit(f'{name}: {len(nums)} values where {dims} needs {total}')
    return nums, dims

def rust_name(name):
    return name.upper()

def nested(nums, dims, per_line):
    if len(dims) == 1:
        rows = [nums[k:k + per_line] for k in range(0, len(nums), per_line)]
        if len(rows) == 1:
            return '[' + ', '.join(map(str, nums)) + ']'
        return '[\n' + ''.join('    ' + ', '.join(map(str, r)) + ',\n' for r in rows) + ']'
    step = len(nums) // dims[0]
    parts = [nested(nums[k * step:(k + 1) * step], dims[1:], per_line) for k in range(dims[0])]
    return '[\n' + ''.join(p + ',\n' for p in parts) + ']'

def table(name, ty, per_line=16):
    nums, dims = body(name)
    if ty.startswith('u') and min(nums) < 0:
        raise SystemExit(f'{name}: negative values for {ty}')
    t = ty
    for d in reversed(dims):
        t = f'[{t}; {d}]'
    return f'pub static {rust_name(name)}: {t} = {nested(nums, dims, per_line)};\n'

LOOKUPS = [
    # Block and transform sizes
    ('Mi_Width_Log2', 'u8'), ('Mi_Height_Log2', 'u8'), ('Num_4x4_Blocks_Wide', 'u8'), ('Num_4x4_Blocks_High', 'u8'),
    ('Size_Group', 'u8'), ('Max_Tx_Size_Rect', 'u8'), ('Max_Tx_Depth', 'u8'), ('Partition_Subsize', 'u8'),
    ('Subsampled_Size', 'u8'), ('Split_Tx_Size', 'u8'), ('Tx_Width', 'u16'), ('Tx_Height', 'u16'),
    ('Tx_Width_Log2', 'u8'), ('Tx_Height_Log2', 'u8'), ('Tx_Size_Sqr', 'u8'), ('Tx_Size_Sqr_Up', 'u8'),
    ('Adjusted_Tx_Size', 'u8'), ('Transform_Row_Shift', 'u8'), ('Wedge_Bits', 'u8'),
    # Modes and contexts
    ('Mode_To_Txfm', 'u8'), ('Intra_Mode_Context', 'u8'), ('Compound_Mode_Ctx_Map', 'u8'),
    ('Palette_Color_Context', 'i8'), ('Palette_Color_Hash_Multipliers', 'u8'), ('Coeff_Base_Ctx_Offset', 'u8'),
    ('Coeff_Base_Pos_Ctx_Offset', 'u8'), ('Mag_Ref_Offset_With_Tx_Class', 'u8'), ('Sig_Ref_Diff_Offset', 'u8'),
    ('Filter_Intra_Mode_To_Intra_Dir', 'u8'), ('Tx_Type_In_Set_Intra', 'u8'), ('Tx_Type_In_Set_Inter', 'u8'),
    ('Tx_Type_Intra_Inv_Set1', 'u8'), ('Tx_Type_Intra_Inv_Set2', 'u8'), ('Tx_Type_Inter_Inv_Set1', 'u8'),
    ('Tx_Type_Inter_Inv_Set2', 'u8'), ('Tx_Type_Inter_Inv_Set3', 'u8'),
    # Segmentation and restoration parameters
    ('Segmentation_Feature_Bits', 'u8'), ('Segmentation_Feature_Signed', 'u8'), ('Segmentation_Feature_Max', 'i32'),
    ('Remap_Lr_Type', 'u8'), ('Wiener_Taps_Mid', 'i32'), ('Sgrproj_Xqd_Mid', 'i32'), ('Wiener_Taps_Min', 'i32'),
    ('Wiener_Taps_Max', 'i32'), ('Wiener_Taps_K', 'i32'), ('Sgrproj_Xqd_Min', 'i32'), ('Sgrproj_Xqd_Max', 'i32'),
    ('Sgr_Params', 'i32'),
    # Motion vectors
    ('Div_Mult', 'i32'), ('Ref_Frame_List', 'u8'), ('Quant_Dist_Weight', 'i32'), ('Quant_Dist_Lookup', 'i32'),
    # Intra prediction
    ('Mode_To_Angle', 'i32'), ('Dr_Intra_Derivative', 'i32'), ('Intra_Filter_Taps', 'i32'),
    ('Intra_Edge_Kernel', 'i32'), ('Sm_Weights_Tx_4x4', 'i32'), ('Sm_Weights_Tx_8x8', 'i32'),
    ('Sm_Weights_Tx_16x16', 'i32'), ('Sm_Weights_Tx_32x32', 'i32'), ('Sm_Weights_Tx_64x64', 'i32'),
    # Inter prediction
    ('Subpel_Filters', 'i32'), ('Warped_Filters', 'i32'), ('Div_Lut', 'i32'), ('Obmc_Mask_2', 'i32'),
    ('Obmc_Mask_4', 'i32'), ('Obmc_Mask_8', 'i32'), ('Obmc_Mask_16', 'i32'), ('Obmc_Mask_32', 'i32'),
    ('Wedge_Master_Oblique_Odd', 'i32'), ('Wedge_Master_Oblique_Even', 'i32'), ('Wedge_Master_Vertical', 'i32'),
    ('Wedge_Codebook', 'u8'), ('Ii_Weights_1d', 'i32'),
    # Quantizers and transforms
    ('Dc_Qlookup', 'i32'), ('Ac_Qlookup', 'i32'), ('Cos128_Lookup', 'i32'), ('Qm_Offset', 'u16'),
    ('Quantizer_Matrix', 'u8'),
    # Loop filters
    ('Cdef_Uv_Dir', 'u8'), ('Div_Table', 'i32'), ('Cdef_Pri_Taps', 'i32'), ('Cdef_Sec_Taps', 'i32'),
    ('Cdef_Directions', 'i32'), ('Upscale_Filter', 'i32'),
    # Film grain
    ('Gaussian_Sequence', 'i32'),
]
SCANS = ['Default_Scan_4x4', 'Mcol_Scan_4x4', 'Mrow_Scan_4x4', 'Default_Scan_4x8', 'Mcol_Scan_4x8', 'Mrow_Scan_4x8',
         'Default_Scan_8x4', 'Mcol_Scan_8x4', 'Mrow_Scan_8x4', 'Default_Scan_8x8', 'Mcol_Scan_8x8', 'Mrow_Scan_8x8',
         'Default_Scan_8x16', 'Mcol_Scan_8x16', 'Mrow_Scan_8x16', 'Default_Scan_16x8', 'Mcol_Scan_16x8',
         'Mrow_Scan_16x8', 'Default_Scan_16x16', 'Mcol_Scan_16x16', 'Mrow_Scan_16x16', 'Default_Scan_32x32',
         'Default_Scan_4x16', 'Mcol_Scan_4x16', 'Mrow_Scan_4x16', 'Default_Scan_16x4', 'Mcol_Scan_16x4',
         'Mrow_Scan_16x4', 'Default_Scan_8x32', 'Default_Scan_32x8', 'Default_Scan_16x32', 'Default_Scan_32x16']

HEADER = ('// Written by gen_tables.py from the AV1 specification\'s text (AOMedia, "AV1 Bitstream & Decoding Process\n'
          '// Specification"); don\'t edit by hand. Each table keeps the specification\'s name, in capitals.\n\n')

out = [HEADER, '//! The specification\'s constant lookup tables.\n\n']
for name, ty in LOOKUPS:
    out.append(table(name, ty, 24 if ty == 'u8' else 16))
for name in SCANS:
    out.append(table(name, 'u16', 16))
open(tables_out, 'w').write(''.join(out))

CDFS = sorted(set(re.findall(r'\b(Default_[A-Za-z0-9_]+_Cdf)\s*(?:\[[^\]]*\]\s*)+=', text)))
out = [HEADER, '//! The specification\'s default cumulative distributions, each with its count (0) at the end.\n\n']
for name in CDFS:
    out.append(table(name, 'u16', 16))
open(cdfs_out, 'w').write(''.join(out))
print(f'{len(LOOKUPS) + len(SCANS)} lookup tables, {len(CDFS)} default CDF tables')
