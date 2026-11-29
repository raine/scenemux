# Generates pixel.woff2, the fixture scene's webfont: a 5x7 pixel face for
# the few characters the fixture uses. Run from this directory:
#   uvx --from fonttools --with brotli python make-font.py
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen

GLYPHS = {
    "S": ["01111", "10000", "10000", "01110", "00001", "00001", "11110"],
    "C": ["01111", "10000", "10000", "10000", "10000", "10000", "01111"],
    "E": ["11111", "10000", "10000", "11110", "10000", "10000", "11111"],
    "N": ["10001", "11001", "10101", "10101", "10011", "10001", "10001"],
    "A": ["01110", "10001", "10001", "11111", "10001", "10001", "10001"],
    "T": ["11111", "00100", "00100", "00100", "00100", "00100", "00100"],
    "F": ["11111", "10000", "10000", "11110", "10000", "10000", "10000"],
    "I": ["11111", "00100", "00100", "00100", "00100", "00100", "11111"],
    "X": ["10001", "10001", "01010", "00100", "01010", "10001", "10001"],
    "U": ["10001", "10001", "10001", "10001", "10001", "10001", "01110"],
    "R": ["11110", "10001", "10001", "11110", "10100", "10010", "10001"],
    "0": ["01110", "10011", "10101", "10101", "10101", "11001", "01110"],
    "1": ["00100", "01100", "00100", "00100", "00100", "00100", "01110"],
    "2": ["01110", "10001", "00001", "00110", "01000", "10000", "11111"],
    "3": ["11110", "00001", "00001", "01110", "00001", "00001", "11110"],
    "4": ["00010", "00110", "01010", "10010", "11111", "00010", "00010"],
    "5": ["11111", "10000", "11110", "00001", "00001", "10001", "01110"],
    "6": ["00110", "01000", "10000", "11110", "10001", "10001", "01110"],
    "7": ["11111", "00001", "00010", "00100", "01000", "01000", "01000"],
    "8": ["01110", "10001", "10001", "01110", "10001", "10001", "01110"],
    "9": ["01110", "10001", "10001", "01111", "00001", "00010", "01100"],
    ".": ["00000", "00000", "00000", "00000", "00000", "01100", "01100"],
}
PX, ADVANCE = 100, 600

names = {c: f"g{ord(c):04X}" for c in GLYPHS}
order = [".notdef", "space"] + list(names.values())
glyphs, metrics = {}, {}
for name in (".notdef", "space"):
    glyphs[name] = TTGlyphPen(None).glyph()
    metrics[name] = (ADVANCE, 0)
for c, rows in GLYPHS.items():
    pen = TTGlyphPen(None)
    xs = []
    for r, row in enumerate(rows):
        for col, bit in enumerate(row):
            if bit == "1":
                x, y = col * PX, (6 - r) * PX
                xs.append(x)
                # Clockwise, as TrueType outer contours are.
                pen.moveTo((x, y))
                pen.lineTo((x, y + PX))
                pen.lineTo((x + PX, y + PX))
                pen.lineTo((x + PX, y))
                pen.closePath()
    glyphs[names[c]] = pen.glyph()
    metrics[names[c]] = (ADVANCE, min(xs))

fb = FontBuilder(1000, isTTF=True)
fb.setupGlyphOrder(order)
fb.setupCharacterMap({32: "space", **{ord(c): n for c, n in names.items()}})
fb.setupGlyf(glyphs)
fb.setupHorizontalMetrics(metrics)
fb.setupHorizontalHeader(ascent=800, descent=-200)
fb.setupNameTable({"familyName": "Scenemux Fixture Pixel", "styleName": "Regular"})
fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
fb.setupPost()
fb.font.flavor = "woff2"
fb.save("pixel.woff2")
