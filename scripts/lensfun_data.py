"""Read the pinned Lensfun snapshot without using the network."""
import hashlib
import io
from pathlib import Path
import re
import tarfile
import xml.etree.ElementTree as ET

DIRECTORY = Path(__file__).resolve().parents[1] / 'native/rtengine/lensfun'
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
