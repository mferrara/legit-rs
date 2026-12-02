#!/usr/bin/env python3
"""Write legit-hashes' reference file for `pdq-v1` and `blockhash-v1`, from the reference code.

The references, each pinned to a commit the script checks:

- PDQ: Meta's C++ reference in ThreatExchange, pdq/cpp. The script compiles pdq_driver.cpp
  against it with g++ and its default flags, so the luma, the Jarosz filter, the DCT, the Torben
  median and the quality score are the reference's own compiled code. The commit is the one the
  PyPI package pdqhash 0.2.9 wraps; the script also hashes every buffer through that package, from
  the luma it computes itself, and stops unless the two agree.
- blockhash: blockhash-python, commonsmachinery's port of the C reference, imported from its
  checkout and called as `blockhash(image, 16)`. Every vector is also hashed with the C reference's
  own `blockhash` function, compiled from blockhash.c with blockhash_driver.c; the file records
  where the two agree.

Clone the references and run the script in a throwaway virtual environment, from the repository
root:

    git clone https://github.com/facebook/ThreatExchange /tmp/ThreatExchange
    git -C /tmp/ThreatExchange checkout 4af74a5ef94ff58b5744379a017b1f44be18bd3a
    git clone https://github.com/commonsmachinery/blockhash-python /tmp/blockhash-python
    git -C /tmp/blockhash-python checkout f28b741a1f6bfff25763ae42dc2190051079998c
    git clone https://github.com/commonsmachinery/blockhash /tmp/blockhash
    git -C /tmp/blockhash checkout a8150ecbeda719afcf8af559f3b7d7e98d941152
    python3 -m venv /tmp/hash-ref && /tmp/hash-ref/bin/pip install -r tools/hash-ref/requirements.txt
    /tmp/hash-ref/bin/python tools/hash-ref/capture_pdq_blockhash.py \\
        --threatexchange /tmp/ThreatExchange --blockhash-python /tmp/blockhash-python \\
        --blockhash /tmp/blockhash

It needs g++ and gcc for x86-64 Linux. It writes
crates/legit-hashes/tests/fixtures/pdq-blockhash.json and the encoded files under
crates/legit-hashes/tests/fixtures/files/. Every buffer comes from a formula below, described in
crates/legit-hashes/tests/fixtures/README.md and repeated in the crate's tests/support/mod.rs.

The script stops, writing nothing, when a check fails:

- a reference checkout isn't at its pinned commit;
- the DCT matrix the compiled PDQ reference holds differs from tools/hash-ref/pdq_table.py's;
- PDQ built with -O2 gives a different hash or quality from PDQ built with the default flags;
- pdqhash 0.2.9 disagrees with the compiled reference given the same luma;
- blockhash-python gives a different hash for an opaque image as RGB and as RGBA.

It reports, and records, how many PDQ vectors change when the reference is built for x86-64-v3,
where GCC contracts a multiply and an add into one fused instruction.
"""

import argparse
import io
import json
import platform
import subprocess
import sys
import tempfile
from importlib.metadata import version
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path

import numpy
import pdqhash
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pdq_table  # noqa: E402

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "crates/legit-hashes/tests/fixtures"
OUTPUT = FIXTURES / "pdq-blockhash.json"
FILES = FIXTURES / "files"
HERE = Path(__file__).resolve().parent

PINS = {
    "threatexchange": "4af74a5ef94ff58b5744379a017b1f44be18bd3a",
    "blockhash-python": "f28b741a1f6bfff25763ae42dc2190051079998c",
    "blockhash": "a8150ecbeda719afcf8af559f3b7d7e98d941152",
}
MASK64 = (1 << 64) - 1


# --- Generators -----------------------------------------------------------------------------------


def splitmix64(seed):
    """SplitMix64: yields 64-bit integers from a seed, as capture.py's noise does."""
    state = seed & MASK64
    while True:
        state = (state + 0x9E3779B97F4A7C15) & MASK64
        z = state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
        yield z ^ (z >> 31)


def generate(spec, width, height):
    """An RGBA buffer, four bytes a pixel, row by row from the top left. Integer formulas only."""
    kind = spec["kind"]
    out = bytearray()
    w1, h1, wh2 = max(width - 1, 1), max(height - 1, 1), max(width + height - 2, 1)
    if kind in ("noise", "noise-alpha", "grey-noise", "hole"):
        rng = splitmix64(spec["seed"])

        def byte():
            return next(rng) >> 56

    for y in range(height):
        for x in range(width):
            if kind == "flat":
                pixel = spec["rgba"]
            elif kind == "gradient":
                pixel = (255 * x // w1, 255 * y // h1, 255 * (x + y) // wh2, 255)
            elif kind == "grey-gradient":
                v = 255 * (x + 2 * y) // max(width - 1 + 2 * (height - 1), 1)
                pixel = (v, v, v, 255)
            elif kind == "noise":
                pixel = (byte(), byte(), byte(), 255)
            elif kind == "noise-alpha":
                pixel = (byte(), byte(), byte(), byte())
            elif kind == "grey-noise":
                v = byte()
                pixel = (v, v, v, 255)
            elif kind == "checker":
                v = 230 if (x // spec["cell"] + y // spec["cell"]) % 2 == 1 else 20
                pixel = (v, 250 - v, v // 2, 255)
            elif kind == "rings":
                d = (x - spec["cx"]) ** 2 + (y - spec["cy"]) ** 2
                pixel = (d % 256, d // 3 % 256, x * y % 256, 255)
            elif kind == "hole":
                x0, y0, x1, y1 = spec["rect"]
                inside = x0 <= x < x1 and y0 <= y < y1
                pixel = (byte(), byte(), byte(), 0 if inside else 255)
            elif kind == "fade":
                pixel = (255 * x // w1, 255 * y // h1, 255 * (x + y) // wh2, 255 * x // w1)
            elif kind == "split":
                pixel = (0, 0, 0, 255) if x < width // 2 else (255, 255, 255, 255)
            else:
                raise SystemExit(f"no generator `{kind}`")
            out += bytes(pixel)
    return bytes(out)


def fnv1a64(data):
    """FNV-1a, 64 bits: the tests check it to prove they generate the same buffer."""
    hash_ = 0xCBF29CE484222325
    for byte in data:
        hash_ = ((hash_ ^ byte) * 0x100000001B3) & MASK64
    return f"{hash_:016x}"


def rgb_of(rgba):
    return bytes(b for i, b in enumerate(rgba) if i % 4 != 3)


def red_of(rgba):
    return rgba[::4]


# --- The vectors ----------------------------------------------------------------------------------


def noise(seed):
    return {"kind": "noise", "seed": seed}


def flat(r, g, b, a=255):
    return {"kind": "flat", "rgba": [r, g, b, a]}


def checker(cell):
    return {"kind": "checker", "cell": cell}


def rings(cx, cy):
    return {"kind": "rings", "cx": cx, "cy": cy}


GRADIENT = {"kind": "gradient"}
GREY_GRADIENT = {"kind": "grey-gradient"}
SPLIT = {"kind": "split"}
FADE = {"kind": "fade"}

# (name, generator, width, height, path): `rgb` hashes the RGB channels through the reference's
# fillFloatLumaFromRGB, `grey` the red channel of a grey buffer through fillFloatLumaFromGrey.
PDQ_VECTORS = [
    ("noise-64x64-a", noise(1), 64, 64, "rgb"),
    ("noise-64x64-b", noise(2), 64, 64, "rgb"),
    ("gradient-64x64", GRADIENT, 64, 64, "rgb"),
    ("checker-64x64", checker(4), 64, 64, "rgb"),
    ("rings-64x64", rings(20, 40), 64, 64, "rgb"),
    ("flat-grey-64x64", flat(128, 128, 128), 64, 64, "rgb"),
    ("flat-black-64x64", flat(0, 0, 0), 64, 64, "rgb"),
    ("flat-colour-200x150", flat(200, 30, 90), 200, 150, "rgb"),
    ("dot-1x1", noise(3), 1, 1, "rgb"),
    ("noise-4x4", noise(4), 4, 4, "rgb"),
    ("gradient-4x80", GRADIENT, 4, 80, "rgb"),
    ("gradient-80x4", GRADIENT, 80, 4, "rgb"),
    ("noise-5x5", noise(5), 5, 5, "rgb"),
    ("gradient-5x9", GRADIENT, 5, 9, "rgb"),
    ("checker-7x7", checker(1), 7, 7, "rgb"),
    ("noise-16x16", noise(6), 16, 16, "rgb"),
    ("checker-16x16", checker(2), 16, 16, "rgb"),
    ("noise-31x47", noise(7), 31, 47, "rgb"),
    ("rings-33x17", rings(10, 5), 33, 17, "rgb"),
    ("noise-63x63", noise(8), 63, 63, "rgb"),
    ("noise-65x65", noise(9), 65, 65, "rgb"),
    ("gradient-63x65", GRADIENT, 63, 65, "rgb"),
    ("noise-100x37", noise(10), 100, 37, "rgb"),
    ("rings-37x100", rings(12, 70), 37, 100, "rgb"),
    ("checker-127x129", checker(5), 127, 129, "rgb"),
    ("noise-128x128", noise(11), 128, 128, "rgb"),
    ("rings-129x129", rings(40, 90), 129, 129, "rgb"),
    ("gradient-200x150", GRADIENT, 200, 150, "rgb"),
    ("noise-255x256", noise(12), 255, 256, "rgb"),
    ("rings-300x200", rings(90, 120), 300, 200, "rgb"),
    ("checker-333x251", checker(13), 333, 251, "rgb"),
    ("noise-257x255", noise(13), 257, 255, "rgb"),
    ("noise-512x384", noise(14), 512, 384, "rgb"),
    ("rings-640x480", rings(400, 100), 640, 480, "rgb"),
    ("checker-1000x750", checker(37), 1000, 750, "rgb"),
    ("gradient-1023x17", GRADIENT, 1023, 17, "rgb"),
    ("noise-17x1023", noise(15), 17, 1023, "rgb"),
    ("noise-999x999", noise(16), 999, 999, "rgb"),
    ("rings-2048x64", rings(700, 30), 2048, 64, "rgb"),
    ("noise-alpha-120x90", {"kind": "noise-alpha", "seed": 17}, 120, 90, "rgb"),
    ("hole-96x96", {"kind": "hole", "seed": 18, "rect": [10, 20, 60, 70]}, 96, 96, "rgb"),
    ("split-128x128", SPLIT, 128, 128, "rgb"),
    ("split-200x100", SPLIT, 200, 100, "rgb"),
    ("grey-gradient-300x200-rgb", GREY_GRADIENT, 300, 200, "rgb"),
    ("grey-gradient-300x200-grey", GREY_GRADIENT, 300, 200, "grey"),
    ("grey-noise-64x64-grey", {"kind": "grey-noise", "seed": 19}, 64, 64, "grey"),
    ("grey-noise-150x100-grey", {"kind": "grey-noise", "seed": 20}, 150, 100, "grey"),
    ("grey-noise-4x4-grey", {"kind": "grey-noise", "seed": 21}, 4, 4, "grey"),
]

BLOCKHASH_VECTORS = [
    ("noise-16x16", noise(31), 16, 16),
    ("noise-32x32", noise(32), 32, 32),
    ("noise-48x80", noise(33), 48, 80),
    ("gradient-64x64", GRADIENT, 64, 64),
    ("checker-64x64", checker(4), 64, 64),
    ("flat-white-32x32", flat(255, 255, 255), 32, 32),
    ("flat-black-32x32", flat(0, 0, 0), 32, 32),
    ("flat-half-32x32", flat(128, 128, 128), 32, 32),
    ("flat-over-half-32x32", flat(128, 128, 129), 32, 32),
    ("flat-light-33x33", flat(200, 200, 200), 33, 33),
    ("split-64x64", SPLIT, 64, 64),
    ("split-31x31", SPLIT, 31, 31),
    ("noise-17x17", noise(34), 17, 17),
    ("noise-15x15", noise(35), 15, 15),
    ("noise-8x8", noise(36), 8, 8),
    ("dot-1x1", noise(37), 1, 1),
    ("gradient-7x5", GRADIENT, 7, 5),
    ("gradient-16x1", GRADIENT, 16, 1),
    ("gradient-1x16", GRADIENT, 1, 16),
    ("noise-20x20", noise(38), 20, 20),
    ("noise-100x37", noise(39), 100, 37),
    ("rings-37x100", rings(12, 70), 37, 100),
    ("checker-33x17", checker(3), 33, 17),
    ("noise-255x255", noise(40), 255, 255),
    ("rings-256x256", rings(90, 160), 256, 256),
    ("noise-300x200", noise(41), 300, 200),
    ("gradient-333x251", GRADIENT, 333, 251),
    ("checker-1000x750", checker(37), 1000, 750),
    ("noise-1023x17", noise(42), 1023, 17),
    ("noise-17x1023", noise(43), 17, 1023),
    ("rings-513x257", rings(200, 60), 513, 257),
    ("noise-640x480", noise(44), 640, 480),
    ("checker-160x120", checker(10), 160, 120),
    ("noise-1200x900", noise(45), 1200, 900),
    ("grey-noise-64x48", {"kind": "grey-noise", "seed": 46}, 64, 48),
    ("grey-gradient-200x150", GREY_GRADIENT, 200, 150),
    ("hole-96x96", {"kind": "hole", "seed": 47, "rect": [16, 16, 64, 48]}, 96, 96),
    ("hole-100x70", {"kind": "hole", "seed": 48, "rect": [5, 10, 77, 41]}, 100, 70),
    ("noise-alpha-64x64", {"kind": "noise-alpha", "seed": 49}, 64, 64),
    ("noise-alpha-75x45", {"kind": "noise-alpha", "seed": 50}, 75, 45),
    ("fade-80x60", FADE, 80, 60),
    ("transparent-40x40", flat(10, 10, 10, 0), 40, 40),
]


# --- Building and running the references ----------------------------------------------------------


def check_pin(name, path):
    head = subprocess.run(["git", "-C", str(path), "rev-parse", "HEAD"], capture_output=True, text=True, check=True)
    if head.stdout.strip() != PINS[name]:
        raise SystemExit(f"{path} is at {head.stdout.strip()}, not the pinned {PINS[name]}")


def build_pdq(threatexchange, build, name, flags):
    cpp = threatexchange / "pdq/cpp"
    sources = [
        HERE / "pdq_driver.cpp",
        cpp / "hashing/pdqhashing.cpp",
        cpp / "hashing/torben.cpp",
        cpp / "downscaling/downscaling.cpp",
        cpp / "common/pdqhashtypes.cpp",
        cpp / "common/pdqhamming.cpp",
    ]
    binary = build / name
    subprocess.run(["g++", *flags, f"-I{threatexchange}", "-o", str(binary), *map(str, sources)], check=True)
    return binary


def build_blockhash_c(blockhash, build):
    source = (blockhash / "blockhash.c").read_text()
    functions = source[: source.index("void process_image")]
    start = functions.index("#ifdef MAGICKWAND_V7")
    end = functions.index("#endif", start) + len("#endif")
    (build / "blockhash_functions.c").write_text(functions[:start] + functions[end:])
    driver = build / "blockhash_driver.c"
    driver.write_text((HERE / "blockhash_driver.c").read_text())
    binary = build / "blockhash-c"
    subprocess.run(["gcc", "-o", str(binary), str(driver), "-lm"], check=True)
    return binary


def run_pdq(binary, records):
    """Hash each (kind, width, height, payload) record; returns (hex, quality) pairs."""
    stdin = b"".join(f"{kind} {width} {height}\n".encode() + payload for kind, width, height, payload in records)
    lines = subprocess.run([str(binary)], input=stdin, capture_output=True, check=True).stdout.decode().splitlines()
    return [(hex_, int(quality)) for hex_, quality in (line.split() for line in lines)]


def run_blockhash_c(binary, records):
    stdin = b"".join(f"{width} {height}\n".encode() + rgba for width, height, rgba in records)
    return subprocess.run([str(binary)], input=stdin, capture_output=True, check=True).stdout.decode().split()


def pdqhash_luma(rgb, width, height):
    """The luma pdqhash 0.2.9 computes in its bindings, before it calls the C++ code."""
    image = numpy.frombuffer(rgb, dtype=numpy.uint8).reshape(height, width, 3)
    return numpy.ascontiguousarray(
        image[:, :, 0] * 0.299 + image[:, :, 1] * 0.587 + image[:, :, 2] * 0.114, dtype=numpy.float32
    )


def pdqhash_hex(bits):
    return f"{int(''.join(str(int(bit)) for bit in bits), 2):064x}"


def load_blockhash_python(path):
    spec = spec_from_file_location("blockhash_python", path / "blockhash.py")
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# --- Encoded files --------------------------------------------------------------------------------


def scene(width, height):
    """An RGB scene for the encoded files: gradients, a disc, a bar, a checked patch and diagonal
    stripes, integer formulas. The texture gives it a PDQ quality of 100, so Meta's 10-bit
    tolerance for other decoders applies to it."""
    out = bytearray()
    for y in range(height):
        for x in range(width):
            disc = (x - 50) ** 2 + (y - 45) ** 2 < 900
            bar = 100 <= x < 130 and y >= 30
            checked = x < 80 and y >= 70 and (x // 6 + y // 5) % 2 == 1
            stripe = (x + 2 * y) // 7 % 3 == 0
            r = 40 + 150 * x // width + (30 if disc else 0) + (50 if checked else 0)
            g = 60 + 120 * y // height + (40 if stripe else 0)
            b = 200 - 100 * (x + y) // (width + height) - (90 if bar else 0)
            out += bytes((r, g, b))
    return bytes(out)


def badge(side):
    """An RGBA image with transparent corners: a disc of colour on nothing."""
    out = bytearray()
    centre = (side - 1) / 2
    for y in range(side):
        for x in range(side):
            inside = (2 * x - 2 * centre) ** 2 + (2 * y - 2 * centre) ** 2 <= (side - 8) ** 2
            out += bytes((200 - x, 40 + y, (x * y) % 200, 255)) if inside else bytes((0, 0, 0, 0))
    return bytes(out)


def encoded_files():
    """(file name, Pillow image, save arguments) for each committed file."""
    scene_image = Image.frombytes("RGB", (160, 120), scene(160, 120))
    grey = scene_image.convert("L")
    return [
        ("scene.png", scene_image, {"format": "PNG"}),
        ("scene-q90.jpg", scene_image, {"format": "JPEG", "quality": 90}),
        ("badge.png", Image.frombytes("RGBA", (96, 96), badge(96)), {"format": "PNG"}),
        ("scene-grey.png", grey, {"format": "PNG"}),
    ]


# --- Main -----------------------------------------------------------------------------------------


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--threatexchange", type=Path, required=True)
    parser.add_argument("--blockhash-python", type=Path, required=True)
    parser.add_argument("--blockhash", type=Path, required=True)
    args = parser.parse_args()
    check_pin("threatexchange", args.threatexchange)
    check_pin("blockhash-python", args.blockhash_python)
    check_pin("blockhash", args.blockhash)
    blockhash_python = load_blockhash_python(args.blockhash_python)

    with tempfile.TemporaryDirectory() as directory:
        build = Path(directory)
        reference = build_pdq(args.threatexchange, build, "pdq-default", [])
        optimised = build_pdq(args.threatexchange, build, "pdq-o2", ["-O2"])
        fused = build_pdq(args.threatexchange, build, "pdq-fma", ["-O2", "-march=x86-64-v3"])
        blockhash_c = build_blockhash_c(args.blockhash, build)

        table = subprocess.run([str(reference)], input=b"table\n", capture_output=True, check=True).stdout.split()
        if [int(bits, 16) for bits in table] != pdq_table.matrix():
            raise SystemExit("the compiled reference's DCT matrix differs from pdq_table.py's")

        # PDQ...
        buffers = [generate(spec, width, height) for _, spec, width, height, _ in PDQ_VECTORS]
        records = [
            (path, width, height, rgb_of(rgba) if path == "rgb" else red_of(rgba))
            for (_, _, width, height, path), rgba in zip(PDQ_VECTORS, buffers)
        ]
        results = run_pdq(reference, records)
        if run_pdq(optimised, records) != results:
            raise SystemExit("PDQ built with -O2 differs from PDQ built with the default flags")
        fused_results = run_pdq(fused, records)
        fused_differs = [name for (name, *_), a, b in zip(PDQ_VECTORS, results, fused_results) if a != b]

        # ...cross-checked with pdqhash 0.2.9, from the luma it computes...
        luma_records, wheel = [], []
        for (name, _, width, height, path), rgba in zip(PDQ_VECTORS, buffers):
            if path != "rgb":
                continue
            rgb = rgb_of(rgba)
            luma_records.append(("luma", width, height, pdqhash_luma(rgb, width, height).astype("<f4").tobytes()))
            bits, quality = pdqhash.compute(numpy.frombuffer(rgb, dtype=numpy.uint8).reshape(height, width, 3))
            wheel.append((name, pdqhash_hex(bits), int(quality)))
        for (name, hex_, quality), (ref_hex, ref_quality) in zip(wheel, run_pdq(reference, luma_records)):
            if (hex_, quality) != (ref_hex, ref_quality):
                raise SystemExit(f"pdqhash and the compiled reference disagree on `{name}`")

        pdq_entries = []
        for (name, spec, width, height, path), rgba, (hex_, quality) in zip(PDQ_VECTORS, buffers, results):
            pdq_entries.append(
                {
                    "name": name,
                    "generator": spec,
                    "width": width,
                    "height": height,
                    "fnv1a64": fnv1a64(rgba),
                    "path": path,
                    "hash": hex_,
                    "quality": quality,
                }
            )

        # blockhash...
        buffers = [generate(spec, width, height) for _, spec, width, height in BLOCKHASH_VECTORS]
        c_hashes = run_blockhash_c(blockhash_c, [(w, h, rgba) for (_, _, w, h), rgba in zip(BLOCKHASH_VECTORS, buffers)])
        blockhash_entries = []
        for (name, spec, width, height), rgba, c_hash in zip(BLOCKHASH_VECTORS, buffers, c_hashes):
            image = Image.frombytes("RGBA", (width, height), rgba)
            hex_ = blockhash_python.blockhash(image, 16)
            if all(a == 255 for a in rgba[3::4]):
                as_rgb = blockhash_python.blockhash(image.convert("RGB"), 16)
                if as_rgb != hex_:
                    raise SystemExit(f"blockhash-python hashes `{name}` differently as RGB")
            blockhash_entries.append(
                {
                    "name": name,
                    "generator": spec,
                    "width": width,
                    "height": height,
                    "fnv1a64": fnv1a64(rgba),
                    "hash": hex_,
                    "c_hash": c_hash,
                }
            )

        # ...and the encoded files, hashed from the pixels Pillow decodes...
        file_entries = []
        encoded = []
        for file_name, image, save in encoded_files():
            buffer = io.BytesIO()
            image.save(buffer, **save)
            data = buffer.getvalue()
            encoded.append((file_name, data))
            decoded = Image.open(io.BytesIO(data))
            decoded.load()
            width, height = decoded.size
            if decoded.mode == "L":
                pdq_record = ("grey", width, height, decoded.tobytes())
            else:
                pdq_record = ("rgb", width, height, decoded.convert("RGB").tobytes())
            [(pdq_hex, pdq_quality)] = run_pdq(reference, [pdq_record])
            blockhash_image = decoded.convert("RGBA" if decoded.mode in ("RGBA", "LA") else "RGB")
            file_entries.append(
                {
                    "file": file_name,
                    "mode": decoded.mode,
                    "width": width,
                    "height": height,
                    "pdq": pdq_hex,
                    "quality": pdq_quality,
                    "blockhash": blockhash_python.blockhash(blockhash_image, 16),
                }
            )

    gcc = subprocess.run(["g++", "--version"], capture_output=True, text=True, check=True).stdout.splitlines()[0]
    reference_file = {
        "about": "Tier B reference for legit-hashes' pdq-v1 and blockhash-v1. Written by "
        "tools/hash-ref/capture_pdq_blockhash.py; do not edit by hand.",
        "tools": {
            "python": platform.python_version(),
            "machine": platform.machine(),
            "g++": gcc,
            "ThreatExchange": PINS["threatexchange"],
            "blockhash-python": PINS["blockhash-python"],
            "blockhash": PINS["blockhash"],
            **{name: version(name) for name in ("pdqhash", "Pillow", "numpy")},
        },
        "checks": {
            "pdq_o2_identical": True,
            "pdqhash_identical": len(wheel),
            "pdq_fma_build_differs": fused_differs,
            "blockhash_c_differs": [e["name"] for e in blockhash_entries if e["c_hash"] != e["hash"]],
        },
        "pdq": {"entries": pdq_entries},
        "blockhash": {"entries": blockhash_entries},
        "files": {"entries": file_entries},
    }
    FILES.mkdir(parents=True, exist_ok=True)
    for file_name, data in encoded:
        (FILES / file_name).write_bytes(data)
    OUTPUT.write_text(json.dumps(reference_file, indent=1, ensure_ascii=True) + "\n")
    print(f"wrote {OUTPUT}", file=sys.stderr)
    print(f"PDQ built for x86-64-v3 differs on: {fused_differs}", file=sys.stderr)
    print(f"blockhash C differs on: {reference_file['checks']['blockhash_c_differs']}", file=sys.stderr)


if __name__ == "__main__":
    main()
