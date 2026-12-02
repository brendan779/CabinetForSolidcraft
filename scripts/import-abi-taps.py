#!/usr/bin/env python3
"""Imports ABI Interiors kitchen taps from the BIM library (vendor-cad/abi-bim), as the sinks are
(scripts/import-abi-sinks.py): a catalog row each and a model from the product's IFC (BENCH-15e).

TAPS holds what each spec drawing prints: the height above the benchtop, the spout's reach from
the tap's centre, the base's diameter (or width) and the thickest benchtop its fixing takes. The
hole is the one ABI's product notes give; where a tap's notes give none, ABI's 35 mm, the hole its
kitchen taps' notes and FAQ ask for. Bridge mixers (two holes), hob spouts (a mixer elsewhere) and
the small filter tap are left out.

Each model is re-oriented so the benchtop's surface under the tap is Z = 0, the tap's centre on
the origin, and its spout pointing to -Y (over the sink in front of it), and written as a binary
STL in vendor-cad/abi/taps/.

    python3 scripts/import-abi-taps.py [--dry-run]
"""
import glob
import json
import math
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import import_abi_handles as h  # noqa: E402

BIM = 'vendor-cad/abi-bim'
OUT_DIR = 'vendor-cad/abi/taps'
CATALOG = 'catalog/hardware/abi-taps.json'
HOLE_DEFAULT = 35
HOLE_DEFAULT_SOURCE = ("not in this tap's notes: ABI's 35 mm, as its kitchen taps' notes print it "
                       "(Elysian and Kingsley commercial pull-outs) and its FAQ advises "
                       "(Elysian Commercial 3-Way Pull-out Filter Tap)")

# name, folder, spec drawing, height, reach, base (diameter, or width for a square base; None: not
# printed), thickest benchtop (None: not printed), hole (None: not in the notes).
TAPS = [
    ('Elysian Kitchen Mixer', 'Elysian Kitchen Mixer', 'Elysian Kitchen Mixer_SPEC.jpg',
     372, 188, 50, 30, None),
    ('Eden Square Kitchen Mixer', 'Eden Square Kitchen Mixer', 'Eden_KitchenMixer_Spec_V2.jpg',
     310, 203, 50, 35, None),
    ('Elysian Commercial Pull-Out Kitchen Mixer', 'Elysian Commecial Pull-Out Kitchen Mixer',
     'Elysian_Commercial_Pull-Out_Kitchen_Mixer_SPEC.jpg', 438, 228, 54, 50, 35),
    ('Elysian Sensor Commercial Pull-Out Kitchen Mixer', 'Elysian Sensor Commercial Pull-Out Kitchen Mixer',
     'ELYSIAN_SENSOR_COMMERCIAL_PULL-OUT_KITCHEN_MIXER_SPEC.jpg', 438, 228, 54, 50, 35),
    ('Elysian Commercial 3-Way Pull-out Filter Tap', 'Elysian Commercial 3-Way Pull-out Filter Tap',
     'Elysian_Commercial_3-Way_Pull-Out_Filter_Tap_SPEC.jpg', 461, 228, 54, 45, 35),
    ('Kingsley Kitchen Mixer', 'Kingsley Kitchen Mixer', 'Kingsley_Kitchen_Mixer_SPEC.jpg',
     370, 188, 55, 35, None),
    ('Kingsley Commercial Pull-Out Kitchen Mixer', 'Kingsley Commercial Pull-Out Kitchen Mixer',
     'Kingsley_Commercial_Pull-Out_Kitchen_Mixer_SPEC2.jpg', 443, 228, 57, None, 35),
    ('Namika Kitchen Mixer', 'Namika Kitchen Mixer', 'Nami_-_Kitchen_Mixer_GALLERY_SPEC-01.jpg',
     372, 188, None, None, None),
    ('Nesso Kitchen Mixer', 'Nesso Kitchen Mixer', 'Nesso_Kitchen_Mixer_SPEC.jpg',
     297, 174, 98, 30, None),
]


def mesh(folder):
    for pattern, parse in (('*.ifc', h.parse_ifc), ('*.fbx', h.parse_fbx)):
        for f in glob.glob(os.path.join(folder, pattern)):
            parsed = parse(f)
            if parsed and parsed[0]:
                return parsed[0]
    return None


def model(folder, height, reach):
    """The mesh in tap axes: Z up from the benchtop's surface, the tap's centre on the origin,
    the spout towards -Y. None without a usable mesh; also the reach measured, to check."""
    tris = mesh(folder)
    if not tris:
        return None
    pts = [p for t in tris for p in t]
    lo = [min(p[i] for p in pts) for i in range(3)]
    hi = [max(p[i] for p in pts) for i in range(3)]
    # IFC is Z up. Units: the scale that makes the model about the printed height or up to twice it
    # (the shank and hoses hang under the top in some models; others stop at the top).
    tall = hi[2] - lo[2]
    scale = next((s for s in (1.0, 10.0, 100.0, 1000.0, 25.4) if 0.9 * height <= tall * s < 2 * height), None)
    if scale is None:
        return None
    # The top's surface: the printed height under the tap's top, or the model's foot if it is shorter.
    bench = max(lo[2], hi[2] - height / scale)
    # The tap's centre: its base plate's, the first 8 mm above the top (a handle low at the back
    # would pull a taller slice off centre).
    body = []
    for slice_mm in (8.0, 20.0, 40.0):
        body = [p for p in pts if bench <= p[2] <= bench + slice_mm / scale]
        if body:
            break
    if not body:
        return None
    cx = (min(p[0] for p in body) + max(p[0] for p in body)) / 2
    cy = (min(p[1] for p in body) + max(p[1] for p in body)) / 2
    # The spout's tip: the farthest point from the centre, high up.
    high = [p for p in pts if p[2] > bench + 0.4 * height / scale]
    tip = max(high, key=lambda p: (p[0] - cx) ** 2 + (p[1] - cy) ** 2)
    dx, dy = tip[0] - cx, tip[1] - cy
    n = math.hypot(dx, dy)
    d = (dx / n, dy / n)
    y = (-d[0] * scale, -d[1] * scale, 0.0)
    z = (0.0, 0.0, scale)
    # Right-handed: X = Y × Z, scaled once.
    x = ((y[1] * z[2] - y[2] * z[1]) / scale, (y[2] * z[0] - y[0] * z[2]) / scale, 0.0)
    measured = round(n * scale)
    return tris, x, y, z, (cx, cy, bench), measured


def notes(folder):
    txt = open(os.path.join(folder, 'product.txt'), encoding='utf-8').read()
    url = re.search(r'Source URL: (\S+)', txt)
    sku = re.search(r'^SKU: (\S+)', txt, re.M)
    price = re.search(r'^Price: \$ ?([\d.,]+)', txt, re.M)
    finishes = re.findall(r'^- ([A-Z][\w ]+): https://www\.abiinteriors\.com\.au/product/', txt, re.M)
    shown = re.search(r'^Product name: .* - (.+)$', txt, re.M)
    return (url.group(1) if url else ''), (sku.group(1) if sku else ''), \
        (float(price.group(1).replace(',', '')) if price else None), finishes, \
        (shown.group(1).strip() if shown else '')


def main(dry):
    os.makedirs(OUT_DIR, exist_ok=True)
    items, report = [], []
    for name, folder, spec, height, reach, base, thickest, hole in TAPS:
        path = os.path.join(BIM, f'BIMobject-{folder}')
        url, sku, price, finishes, shown = notes(path)
        slug = h.slug(name)
        article = f'ABI-TAP-{slug.upper()}'
        m = model(path, height, reach)
        measured = None
        if m:
            tris, x, y, z, origin, measured = m
            if not dry:
                h.write_stl(os.path.join(OUT_DIR, f'{article}.stl'), tris, x, y, z, origin)
        report.append((name, reach, measured))
        params = {'height': height, 'reach': reach, 'hole_diameter': hole or HOLE_DEFAULT}
        if base:
            params['base_diameter'] = base
        if thickest:
            params['max_benchtop_thickness'] = thickest
        if price:
            params['price_aud'] = price
        hole_note = 'the hole from its product notes' if hole else f'the hole {HOLE_DEFAULT_SOURCE}'
        items.append({
            'id': f'tap.abi.{slug}', 'brand': 'ABI Interiors', 'article': article,
            'family': f'ABI {name.split()[0]}', 'variant': name, 'kind': 'tap',
            'parameters': params,
            'source': {
                'url': (f'ABI Interiors {name} ({url}); price and SKU {sku} for the {shown or "listed"} '
                        f'finish; finishes {", ".join(finishes) or "as listed"} (product.txt of the '
                        f'BIMobject download); height, reach, base and thickest benchtop from ABI\'s spec '
                        f'drawing {spec} ("dimensions are nominal measurements only"); {hole_note}; model '
                        f'from the product\'s IFC by scripts/import-abi-taps.py'),
                'document_date': '2026-10-31', 'retrieved': '2026-12-02', 'verified': False,
            },
        })
    doc = {
        'brand': 'ABI Interiors', 'website': 'https://www.abiinteriors.com.au',
        'notes': ('ABI kitchen taps (BENCH-15e), from the BIM library downloads: height above the top, '
                  'the spout\'s reach, the base, the thickest benchtop the fixing takes and the hole, '
                  'from the spec drawings and product notes; models re-oriented from the IFC, the top\'s '
                  'surface at Z = 0 and the spout to -Y. Not verified by a person.'),
        'items': items,
    }
    for r in report:
        print(*r)
    if not dry:
        open(CATALOG, 'w').write(json.dumps(doc, indent=2, ensure_ascii=False) + '\n')


if __name__ == '__main__':
    main('--dry-run' in sys.argv)
