import sys, os
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer
from fontTools import subset
src, outdir = sys.argv[1], sys.argv[2]
JOBS = [
  ('bricolagegrotesque_BricolageGrotesque[opsz,wdth,wght].ttf', 'BricolageGrotesque', {'opsz': 14, 'wdth': 100}),
  ('inter_Inter[opsz,wght].ttf', 'Inter', {'opsz': 14}),
  ('figtree_Figtree[wght].ttf', 'Figtree', {}),
  ('manrope_Manrope[wght].ttf', 'Manrope', {}),
  ('instrumentsans_InstrumentSans[wdth,wght].ttf', 'InstrumentSans', {'wdth': 100}),
  ('schibstedgrotesk_SchibstedGrotesk[wght].ttf', 'SchibstedGrotesk', {}),
]
RANGES = "U+0020-007E,U+00A0-024F,U+0259,U+02B0-02FF,U+0300-036F,U+0370-03FF,U+0400-052F,U+1E00-1EFF,U+2000-206F,U+2070-209F,U+20A0-20CF,U+2100-214F,U+2150-218F,U+2190-21FF,U+2200-22FF,U+2460-24FF,U+25A0-25FF,U+2600-26FF,U+2700-27BF,U+FB00-FB06,U+FEFF,U+FFFD"
for fn, name, fixed in JOBS:
    for w, style in ((400, 'Regular'), (600, 'SemiBold')):
        f = TTFont(os.path.join(src, fn))
        loc = dict(fixed); loc['wght'] = w
        inst = instancer.instantiateVariableFont(f, loc, updateFontNames=False)
        opts = subset.Options()
        opts.layout_features = ['*']
        opts.hinting = False
        opts.name_IDs = ['*']; opts.name_languages = ['*']; opts.name_legacy = True
        opts.notdef_outline = True
        opts.glyph_names = False
        opts.drop_tables += ['STAT', 'DSIG']
        s = subset.Subsetter(opts)
        s.populate(unicodes=subset.parse_unicodes(RANGES))
        s.subset(inst)
        out = os.path.join(outdir, f'{name}-{style}.ttf')
        inst.save(out)
        o = inst['OS/2']; h = inst['hhea']
        print(f'{out.split("/")[-1]:32} {os.path.getsize(out)//1024:4} KB  upem {inst["head"].unitsPerEm} cap {o.sCapHeight} x {o.sxHeight} hhea {h.ascent}/{h.descent}/{h.lineGap} weight {o.usWeightClass} glyphs {len(inst.getGlyphOrder())} fvar {"fvar" in inst}')
