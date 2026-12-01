#!/usr/bin/env python3
"""Write legit-hashes' tier B reference file from Python ImageHash.

Generates small procedural luma buffers at each image hash's working size (8x8 for average-v1,
9x8 for difference-v1, 32x32 for perceptual-v1), hashes them with the reference implementation,
Python ImageHash 4.3.2, and writes buffers and hashes to
crates/legit-hashes/tests/fixtures/reference.json. A buffer already at working size isn't
resampled, so the crate must match these hashes bit for bit. It also records RGB buffers with the
luma Pillow's convert("L") gives them, and SipHash-2-4 vectors.

Run it in a throwaway virtual environment, from the repository root:

    python3 -m venv /tmp/hash-ref && /tmp/hash-ref/bin/pip install -r tools/hash-ref/requirements.txt
    /tmp/hash-ref/bin/python tools/hash-ref/capture.py

The formulas that generate each buffer are below, and described in
crates/legit-hashes/tests/fixtures/README.md. The file records the tools and versions used. The
script stops, writing nothing, when a check fails:

- resizing a buffer to its own size must leave its pixels unchanged;
- for each 32x32 buffer, no kept DCT coefficient may lie within 1e-6 of the median, because the
  crate sums in a different order from scipy's FFT and a near-tie could legitimately flip;
- Pillow's convert("L") must equal (19595 R + 38470 G + 7471 B + 32768) >> 16 for every one of
  the 2^24 RGB colours;
- the pure-Python SipHash-2-4 must give the published test vector.
"""

import json
import platform
import string
import sys
from importlib.metadata import version
from pathlib import Path

import imagehash
import numpy
import scipy.fftpack
from PIL import Image

OUTPUT = Path(__file__).resolve().parents[2] / "crates/legit-hashes/tests/fixtures/reference.json"
MARGIN = 1e-6
MASK64 = (1 << 64) - 1


# --- Seeded noise ---------------------------------------------------------------------------------


def splitmix64(seed):
    """SplitMix64: yields 64-bit integers from a seed. Fully specified, so the noise is reproducible."""
    state = seed & MASK64
    while True:
        state = (state + 0x9E3779B97F4A7C15) & MASK64
        z = state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
        yield z ^ (z >> 31)


def noise(width, height, seed):
    """Each pixel is the top byte of the next SplitMix64 output, row by row."""
    numbers = splitmix64(seed)
    return [[next(numbers) >> 56 for _ in range(width)] for _ in range(height)]


# --- The buffers ----------------------------------------------------------------------------------


def grid(width, height, formula):
    return [[formula(x, y) for x in range(width)] for y in range(height)]


def disc(width, height, cx, cy, radius, inside, outside):
    """A disc: pixels whose centre lies within `radius` of (cx, cy) are `inside`."""
    return grid(
        width,
        height,
        lambda x, y: inside if (x + 0.5 - cx) ** 2 + (y + 0.5 - cy) ** 2 <= radius**2 else outside,
    )


def average_buffers():
    w, h = 8, 8
    return {
        "flat": grid(w, h, lambda x, y: 128),
        "gradient-horizontal": grid(w, h, lambda x, y: x * 36),
        "gradient-diagonal": grid(w, h, lambda x, y: (x + y) * 18),
        "checkerboard": grid(w, h, lambda x, y: 255 if (x + y) % 2 else 0),
        "checkerboard-2": grid(w, h, lambda x, y: 200 if (x // 2 + y // 2) % 2 else 40),
        "disc": disc(w, h, 3.5, 4.0, 2.6, 220, 30),
        "noise-1": noise(w, h, 1),
        "noise-2": noise(w, h, 2),
    }


def difference_buffers():
    w, h = 9, 8
    return {
        "flat": grid(w, h, lambda x, y: 128),
        "gradient-horizontal": grid(w, h, lambda x, y: x * 30),
        "gradient-reversed": grid(w, h, lambda x, y: 240 - x * 30),
        "gradient-diagonal": grid(w, h, lambda x, y: (x * 7 + y * 13) % 256),
        "checkerboard": grid(w, h, lambda x, y: 255 if (x + y) % 2 else 0),
        "disc": disc(w, h, 4.5, 4.0, 3.1, 220, 30),
        "noise-1": noise(w, h, 1),
        "noise-2": noise(w, h, 2),
    }


def perceptual_buffers():
    w, h = 32, 32
    return {
        "gradient-quadratic": grid(w, h, lambda x, y: (x * x + 2 * y * y + x * y) * 255 // 3844),
        "gradient-radial": grid(w, h, lambda x, y: ((x - 9) ** 2 + (y - 21) ** 2) * 255 // 1508),
        "checkerboard": grid(w, h, lambda x, y: 200 if ((x + 2) // 5 + (y + 1) // 7) % 2 else 40),
        "disc": disc(w, h, 13.3, 18.6, 8.7, 210, 35),
        "noise-1": noise(w, h, 1),
        "noise-2": noise(w, h, 2),
        "noise-3": noise(w, h, 3),
    }


# --- Hashing with the reference -------------------------------------------------------------------


def image_of(rows):
    image = Image.fromarray(numpy.array(rows, dtype=numpy.uint8))
    assert image.mode == "L"
    return image


def check_not_resampled(image, size):
    """The reference resizes to working size; at working size that must change nothing."""
    resized = image.resize(size, Image.Resampling.LANCZOS)
    if resized.tobytes() != image.tobytes():
        raise SystemExit(f"resizing a {size} buffer to its own size changed its pixels")


def dct_margin(rows, name):
    """The smallest distance between a kept DCT coefficient and their median, as ImageHash computes them."""
    pixels = numpy.asarray(image_of(rows))
    dct = scipy.fftpack.dct(scipy.fftpack.dct(pixels, axis=0), axis=1)
    low = dct[:8, :8]
    margin = float(numpy.min(numpy.abs(low - numpy.median(low))))
    if margin < MARGIN:
        raise SystemExit(f"perceptual buffer `{name}` has a coefficient within {margin:.3g} of the median")
    return margin


def image_entries():
    sets = [
        ("average-v1", average_buffers(), imagehash.average_hash, (8, 8)),
        ("difference-v1", difference_buffers(), imagehash.dhash, (9, 8)),
        ("perceptual-v1", perceptual_buffers(), imagehash.phash, (32, 32)),
    ]
    entries = []
    for algorithm, buffers, hasher, size in sets:
        for name, rows in buffers.items():
            image = image_of(rows)
            check_not_resampled(image, size)
            entry = {
                "algorithm": algorithm,
                "name": name,
                "width": size[0],
                "height": size[1],
                "pixels": image.tobytes().hex(),
                "hash": str(hasher(image)),
            }
            if algorithm == "perceptual-v1":
                entry["dct_margin"] = dct_margin(rows, name)
            entries.append(entry)
    return entries


# --- Luma -----------------------------------------------------------------------------------------


def luma_formula(r, g, b):
    return (19595 * r + 38470 * g + 7471 * b + 32768) >> 16


def check_luma_formula():
    """Compare Pillow's convert("L") with the integer formula over the whole RGB cube."""
    cube = numpy.arange(1 << 24, dtype=numpy.uint32)
    rgb = numpy.stack([(cube >> 16) & 255, (cube >> 8) & 255, cube & 255], axis=-1).astype(numpy.uint8)
    pillow = numpy.asarray(Image.fromarray(rgb.reshape(4096, 4096, 3)).convert("L")).reshape(-1)
    r, g, b = (rgb[:, i].astype(numpy.uint64) for i in range(3))
    formula = ((19595 * r + 38470 * g + 7471 * b + 32768) >> 16).astype(numpy.uint8)
    mismatches = int(numpy.count_nonzero(pillow != formula))
    if mismatches:
        raise SystemExit(f"Pillow's convert(\"L\") differs from the formula for {mismatches} colours")


def luma_entries():
    numbers = splitmix64(7)
    buffers = {
        "primaries": [[(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255)]],
        "greys": [[(v, v, v) for v in (0, 1, 127, 128, 254, 255)]],
        "mixed": [[(12, 200, 99), (250, 3, 140), (77, 77, 0), (1, 254, 128)]],
        "noise": [[tuple(next(numbers) >> 56 for _ in range(3)) for _ in range(8)] for _ in range(4)],
    }
    entries = []
    for name, rows in buffers.items():
        array = numpy.array(rows, dtype=numpy.uint8)
        image = Image.fromarray(array)
        assert image.mode == "RGB"
        luma = image.convert("L").tobytes()
        expected = bytes(luma_formula(*pixel) for row in rows for pixel in row)
        if luma != expected:
            raise SystemExit(f"luma buffer `{name}`: Pillow and the formula disagree")
        entries.append(
            {
                "name": name,
                "width": image.width,
                "height": image.height,
                "rgb": image.tobytes().hex(),
                "luma": luma.hex(),
            }
        )
    return entries


# --- SipHash-2-4 and simhash-v1 -------------------------------------------------------------------


def rotl(x, b):
    return ((x << b) | (x >> (64 - b))) & MASK64


def siphash24(key, data):
    """SipHash-2-4 of `data` under the 16-byte `key`, as the 64-bit value (the paper prints it in hex)."""
    k0 = int.from_bytes(key[:8], "little")
    k1 = int.from_bytes(key[8:], "little")
    v = [k0 ^ 0x736F6D6570736575, k1 ^ 0x646F72616E646F6D, k0 ^ 0x6C7967656E657261, k1 ^ 0x7465646279746573]

    def rounds(count):
        for _ in range(count):
            v[0] = (v[0] + v[1]) & MASK64
            v[1] = rotl(v[1], 13) ^ v[0]
            v[0] = rotl(v[0], 32)
            v[2] = (v[2] + v[3]) & MASK64
            v[3] = rotl(v[3], 16) ^ v[2]
            v[0] = (v[0] + v[3]) & MASK64
            v[3] = rotl(v[3], 21) ^ v[0]
            v[2] = (v[2] + v[1]) & MASK64
            v[1] = rotl(v[1], 17) ^ v[2]
            v[2] = rotl(v[2], 32)

    tail = len(data) % 8
    for i in range(0, len(data) - tail, 8):
        m = int.from_bytes(data[i : i + 8], "little")
        v[3] ^= m
        rounds(2)
        v[0] ^= m
    m = int.from_bytes(data[len(data) - tail :] + bytes(7 - tail), "little") | ((len(data) & 255) << 56)
    v[3] ^= m
    rounds(2)
    v[0] ^= m
    v[2] ^= 0xFF
    rounds(4)
    return v[0] ^ v[1] ^ v[2] ^ v[3]


def siphash_entries():
    published = siphash24(bytes(range(16)), bytes(range(15)))
    if f"{published:016x}" != "a129ca6149be45e5":
        raise SystemExit("the pure-Python SipHash-2-4 doesn't give the published test vector")
    inputs = [b"", b"a", b"hello", "größe".encode(), bytes(range(64))]
    return [{"input": data.hex(), "u64": f"{siphash24(bytes(16), data):016x}"} for data in inputs]


def words(text):
    separators = set(" \t\n\x0c\r") | set(string.punctuation)
    word = []
    for char in text + " ":
        if char in separators:
            if word:
                yield "".join(word)
            word = []
        else:
            word.append(char.lower() if "A" <= char <= "Z" else char)


def shingles(text, size):
    if not text:
        return []
    size = min(size, len(text))
    return [text[i : i + size] for i in range(len(text) - size + 1)]


def simhash(features):
    sums = [0] * 64
    for feature, weight in features:
        bits = siphash24(bytes(16), feature.encode())
        for i in range(64):
            sums[i] += weight if bits >> i & 1 else -weight
    return f"{sum(1 << i for i in range(64) if sums[i] > 0):016x}"


def simhash_entries():
    texts = [
        "",
        "hello",
        "Hello, world! Hello again.",
        "The quick brown fox jumps over the lazy dog",
        "Don't PANIC: Größe 42!",
        "tab\tline\nfeed\x0bvertical\x0cform\rreturn",
    ]
    entries = []
    for text in texts:
        entries.append({"tokeniser": "words-v1", "text": text, "hash": simhash((w, 1) for w in words(text))})
        entries.append({"tokeniser": "shingles-v1", "size": 3, "text": text, "hash": simhash((s, 1) for s in shingles(text, 3))})
    return entries


# --- Output ---------------------------------------------------------------------------------------


def main():
    check_luma_formula()
    reference = {
        "about": "Tier B reference for legit-hashes. Written by tools/hash-ref/capture.py; do not edit by hand.",
        "source": "ImageHash",
        "tools": {
            "python": platform.python_version(),
            **{name: version(name) for name in ("ImageHash", "Pillow", "numpy", "scipy", "PyWavelets")},
        },
        "images": {
            "source": "ImageHash 4.3.2: average_hash, dhash and phash with their default arguments",
            "dct_margin": f"each perceptual-v1 entry's smallest |coefficient - median|; at least {MARGIN}",
            "entries": image_entries(),
        },
        "luma": {
            "source": "Pillow convert(\"L\"), checked equal to the v1 formula for all 2^24 RGB colours",
            "entries": luma_entries(),
        },
        "siphash": {
            "source": "the pure-Python SipHash-2-4 in capture.py, checked against the published vector; key (0, 0)",
            "entries": siphash_entries(),
        },
        "simhash": {
            "source": "independent-python: capture.py's own implementation of simhash-v1, words-v1 and shingles-v1",
            "entries": simhash_entries(),
        },
    }
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    OUTPUT.write_text(json.dumps(reference, indent=1, ensure_ascii=True) + "\n")
    print(f"wrote {OUTPUT}", file=sys.stderr)


if __name__ == "__main__":
    main()
