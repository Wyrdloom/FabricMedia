import re, sys
src = open(sys.argv[1]).read()
def arr(name):
    m = re.search(r'\b' + re.escape(name) + r'(\[[^\]]*\])+\s*=\s*\{', src)
    i = m.end(); depth = 1; j = i
    while depth:
        c = src[j]
        if c == '{': depth += 1
        elif c == '}': depth -= 1
        j += 1
    body = src[i:j-1]
    body = re.sub(r'/\*.*?\*/', '', body, flags=re.S)
    return body
def nums(body):
    return [t.rstrip('f') for t in re.findall(r'-?[0-9]+(?:\.[0-9]*)?(?:e-?[0-9]+)?f?', body)]
def rows(body):
    return [nums(r) for r in re.findall(r'\{([^{}]*)\}', body)]
def fl(v):
    return v if ('.' in v or 'e' in v) else v + '.0'
out = ["// Tables from minimp3 (https://github.com/lieff/minimp3, public domain under CC0 1.0), written by",
       "// `gen_mp3_tables.py` from its source: the ISO 11172-3 and 13818-3 tables in the forms its decoder reads them.",
       "#![allow(clippy::unreadable_literal, clippy::excessive_precision)]", ""]
def emit(rust, ty, vals, per=16):
    lines = [", ".join(vals[k:k+per]) for k in range(0, len(vals), per)]
    out.append(f"pub const {rust}: [{ty}; {len(vals)}] = [\n    " + ",\n    ".join(lines) + ",\n];\n")
def emit2(rust, ty, rs, width):
    inner = []
    for r in rs:
        r = r + ['0'] * (width - len(r))
        inner.append("[" + ", ".join(r) + "]")
    out.append(f"pub const {rust}: [[{ty}; {width}]; {len(rs)}] = [\n    " + ",\n    ".join(inner) + ",\n];\n")
hr = rows(arr('halfrate'))
out.append("pub const HALFRATE: [[[u8; 15]; 3]; 2] = [\n" + ",\n".join("    [" + ", ".join("[" + ", ".join(r) + "]" for r in hr[k*3:k*3+3]) + "]" for k in range(2)) + ",\n];\n")
emit("BITALLOC_CODE_TAB", "u8", nums(arr('g_bitalloc_code_tab')))
emit2("SCF_LONG", "u8", rows(arr('g_scf_long')), 23)
emit2("SCF_SHORT", "u8", rows(arr('g_scf_short')), 40)
emit2("SCF_MIXED", "u8", rows(arr('g_scf_mixed')), 40)
emit2("SCF_PARTITIONS", "u8", rows(arr('g_scf_partitions')), 28)
emit("SCFC_DECODE", "u8", nums(arr('g_scfc_decode')))
emit("MOD", "u8", nums(arr('g_mod')))
emit("PREAMP", "u8", nums(arr('g_preamp')))
emit("EXPFRAC", "f32", [fl(v) for v in nums(arr('g_expfrac'))])
emit("POW43", "f32", [fl(v) for v in nums(arr('g_pow43'))], 8)
emit("TABS", "i16", nums(arr('tabs')), 24)
emit("TAB32", "u8", nums(arr('tab32')))
emit("TAB33", "u8", nums(arr('tab33')))
emit("TABINDEX", "u16", nums(arr('tabindex')))
emit("LINBITS", "u8", nums(arr('g_linbits')))
emit("PAN", "f32", [fl(v) for v in nums(arr('g_pan'))])
aa = rows(arr('g_aa'))
out.append("pub const AA: [[f32; 8]; 2] = [\n    [" + ", ".join(fl(v) for v in aa[0]) + "],\n    [" + ", ".join(fl(v) for v in aa[1]) + "],\n];\n")
emit("TWID9", "f32", [fl(v) for v in nums(arr('g_twid9'))], 9)
emit("TWID3", "f32", [fl(v) for v in nums(arr('g_twid3'))])
mw = rows(arr('g_mdct_window'))
out.append("pub const MDCT_WINDOW: [[f32; 18]; 2] = [\n    [" + ", ".join(fl(v) for v in mw[0]) + "],\n    [" + ", ".join(fl(v) for v in mw[1]) + "],\n];\n")
emit("SEC", "f32", [fl(v) for v in nums(arr('g_sec'))], 12)
emit("WIN", "f32", [fl(v) for v in nums(arr('g_win'))])
open(sys.argv[2], 'w').write("\n".join(out))
