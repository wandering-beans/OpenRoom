"""Read the pinned Lensfun snapshot without using the network."""
import hashlib
import io
from pathlib import Path
import re
import tarfile
import xml.etree.ElementTree as ET

DIRECTORY = Path(__file__).resolve().parents[1] / 'native/camera/lensfun'
ARCHIVE = DIRECTORY / 'version_1.tar.bz2'
PIN = DIRECTORY / 'sha256.txt'

def profiles(blob=None):
    if blob is None:
        blob = ARCHIVE.read_bytes()
        if hashlib.sha256(blob).hexdigest() != PIN.read_text().strip():
            raise ValueError('Lensfun snapshot checksum mismatch')
    result = {}
    with tarfile.open(fileobj=io.BytesIO(blob), mode='r:bz2') as archive:
        for member in archive:
            name = member.name
            if (not member.isfile() or not re.fullmatch(r'[\w.-]+\.xml', name, re.ASCII)
                    or member.size > 8_000_000 or name in result
                    or len(result) >= 256 or sum(map(len, result.values())) + member.size > 32_000_000):
                raise ValueError(f'Unexpected Lensfun archive member: {name}')
            data = archive.extractfile(member).read()
            root = ET.fromstring(data)
            if root.tag != 'lensdatabase' or root.get('version') != '1':
                raise ValueError(f'Unsupported Lensfun database in {name}')
            result[name] = data
    if not result:
        raise ValueError('Empty Lensfun database')
    return result

# Camera-reported names verified against RAW metadata. Mount restricts the calibration target.
ALIASES = (
    # Rawler writes this LensModel to a linear DNG in place of the Nikon maker notes.
    ('nikon', 'AF-S Zoom-Nikkor 24-85mm f/3.5-4.5G IF-ED VR', 'Nikon', 'Nikon AF-S Nikkor 24-85 mm f/3.5-4.5G ED VR', 'Nikon F AF'),
    ('nikon', 'AF-S NIKKOR 24-70mm f/2.8G ED', 'Nikon', 'Nikon AF-S Zoom-Nikkor 24-70mm f/2.8G ED', 'Nikon F AF'),
    ('nikon', 'SP 35mm f/1.8 Di VC USD (F012)', 'Tamron', 'Tamron SP 35mm f/1.8 Di VC USD F012', 'Nikon F AF'),
    ('omdigitalsolutions', 'OLYMPUS M.7-14mm F2.8', 'Olympus', 'Olympus M.Zuiko Digital ED 7-14mm f/2.8 Pro', 'Micro 4/3 System'),
    ('olympus', 'OLYMPUS M.7-14mm F2.8', 'Olympus', 'Olympus M.Zuiko Digital ED 7-14mm f/2.8 Pro', 'Micro 4/3 System'),
    ('sony', 'E 60mm F2.8', 'Sigma', 'Sigma 60mm f/2.8 DN', 'Sony E'),
    ('samsung', 'NX 16-50mm F3.5-5.6 Power Zoom', 'Samsung', 'Samsung NX 16-50mm f/3.5-5.6 PZ ED OIS', 'Samsung NX'),
    ('samsung', 'Samsung NX 16-50mm F3.5-5.6 Power Zoom ED OIS', 'Samsung', 'Samsung NX 16-50mm f/3.5-5.6 PZ ED OIS', 'Samsung NX'),
)


def name_key(name):
    return name.translate(str.maketrans('ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz', ' \t\r\n\v\f'))


def name_index(files):
    """Index names, keeping the upstream calibration and every colliding model intact."""
    entries = set()
    targets = set()
    spellings = {}
    for data in files.values():
        for lens in ET.fromstring(data).findall('lens'):
            maker, model = (lens.findtext(field) for field in ('maker', 'model'))
            if not maker or not model or any(c in maker + model for c in '\t\r\n\0'):
                raise ValueError('Invalid Lensfun maker or model')
            for mount in lens.findall('mount'):
                targets.add((maker, model, mount.text))
            names = {model, maker + ' ' + model}
            prefix = maker + ' '
            if model.lower().startswith(prefix.lower()):
                names.add(model[len(prefix):])
            for n in names:
                if not n:
                    continue
                key = name_key(n)
                entries.add((key, '', maker, model))
                for mount in lens.findall('mount'):
                    spellings.setdefault((mount.text, key), set()).add((maker, model))
    for camera, alias, maker, model, mount in ALIASES:
        if (maker, model, mount) not in targets:
            raise ValueError(f'Review Lensfun alias {alias}: {model} missing on {mount}')
        key = name_key(alias)
        matches = spellings.setdefault((mount, key), set())
        matches.add((maker, model))
        if len(matches) != 1:
            raise ValueError(f'Review ambiguous Lensfun alias {alias} on {mount}')
        entries.add((key, camera, maker, model))
    for generation in ('', ' II'):
        exif = f'EF24-105mm f/4L IS{generation} USM'
        model = f'Canon EF 24-105mm f/4L IS{generation} USM'
        if spellings.get(('Canon EF', name_key(exif))) != {('Canon', model)}:
            raise ValueError(f'Review Lensfun generation match for {exif}')
    return ''.join('\t'.join(row) + '\n' for row in sorted(entries)).encode('utf-8')


def compile_profiles():
    """Store the reviewed optical models as small, ordered coefficient tables."""
    files = profiles()
    name_index(files)  # validate aliases and generation collisions
    entries = [node for data in files.values() for node in ET.fromstring(data)]
    mounts = {m.findtext('name'): [n.text for n in m.findall('compat')]
              for m in entries if m.tag == 'mount'}
    cameras, lenses = {}, []
    for item in entries:
        maker, model = item.findtext('maker'), item.findtext('model')
        if item.tag == 'camera':
            mount = item.findtext('mount')
            key = name_key(model)
            manufacturer = name_key(maker)
            key = manufacturer + key.removeprefix(manufacturer)
            cameras[key] = ([mount, *mounts.get(mount, [])], float(item.findtext('cropfactor')))
        if item.tag != 'lens':
            continue
        distortion, tca, vignette = [], [], []
        for p in item.findall('calibration/*'):
            f = float(p.get('focal'))
            kind = p.get('model')
            def coef(name, default=0):
                return float(p.get(name, default))
            if p.tag == 'distortion':
                if kind == 'ptlens':
                    a, b, c = [coef(k) for k in 'abc']
                    coeff = [1-a-b-c, c, b, a, 0]
                elif kind == 'poly3':
                    coeff = [1-coef('k1'), 0, coef('k1'), 0, 0]
                elif kind == 'poly5':
                    coeff = [1, 0, coef('k1'), 0, coef('k2')]
                else:
                    raise ValueError(f'Unsupported distortion model {kind}')
                distortion.append((f, coeff))
            elif p.tag == 'tca' and kind in ('linear', 'poly3'):
                tca.append((f, [v for c in 'rb' for v in
                                (coef('v'+c, coef('k'+c, 1)), coef('c'+c), coef('b'+c))]))
            elif p.tag == 'vignetting' and kind == 'pa':
                vignette.append([f, coef('aperture'), coef('distance'), coef('k1'), coef('k2'), coef('k3')])
            elif p.tag != 'real-focal-length':
                raise ValueError(f'Unsupported calibration {p.tag}/{kind}')
        if not (distortion or tca or vignette):
            continue
        a, b = map(float, item.findtext('aspect-ratio', '3:2').split(':'))
        lenses.append(dict(name=maker+' '+model, model=model, mounts=[n.text for n in item.findall('mount')],
                           crop=float(item.findtext('cropfactor')), aspect=a/b,
                           projection=item.findtext('type', 'rectilinear'),
                           distortion=sorted(distortion), tca=sorted(tca), vignette=vignette))
    aliases = {make+':'+name_key(name): maker+' '+model for make, name, maker, model, _ in ALIASES}
    return dict(cameras=cameras, lenses=lenses, aliases=aliases)


if __name__ == '__main__':
    import json
    import sys
    import zlib
    data = json.dumps(compile_profiles(), separators=(',', ':'), allow_nan=False).encode('utf-8')
    Path(sys.argv[1]).write_bytes(zlib.compress(data))
