#!/usr/bin/env python3
"""Write legit-hashes' reference files for its two MinHash definitions, from the Python library datasketch.

The crate's two definitions are datasketch 2.0.0's two 32-bit schemes, with seed 1 and 128
permutations:

- `minhash-v1` is datasketch 2.0.0's default, `MinHash(num_perm=128, seed=1)`, whose scheme is
  `affine32`: the feature hash sha1_hash32, pre-mixed with MurmurHash3's 32-bit finalizer, then
  `a * h + b` modulo 2^32 for each permutation, with an odd `a`.
- `minhash-legacy-v1` is `MinHash(num_perm=128, seed=1, scheme="legacy")`: sha1_hash32, then
  `((a * h + b) mod 2^64) mod (2^61 - 1)`, truncated to 32 bits. It was datasketch's default from
  1.1.3, when it began drawing permutations with NumPy, until 2.0.0.

The script pins datasketch 2.0.0 and checks it. It does three things:

- With --table affine32 or --table legacy, it prints the 128 permutation pairs (a, b) datasketch
  draws from NumPy's legacy generator at seed 1 for that scheme, as the Rust table in
  crates/legit-hashes/src/minhash.rs or src/minhash_legacy.rs. Each table is frozen with its
  definition: the output must never change.
- Otherwise it hashes every feature set below with datasketch under both schemes and writes
  crates/legit-hashes/tests/fixtures/minhash-affine32.json and minhash-legacy.json, with the
  permutation pairs, so the crate's tests can check its tables and its arithmetic independently.
  Writing the files needs --datasketch-1 PYTHON, an interpreter with datasketch 1.9.0, the last
  release before 2.0.0, whose default MinHash has no scheme argument: the script runs every set
  through it too, stops unless every signature is the legacy one, and records the check, which the
  crate's tests require.

The legacy file holds every feature set and every signature in full. To keep the crate small, the
affine32 file names the same sets in the same order without repeating them, and holds, for each,
the FNV-1a hash of its features, the SHA-1 of the signature's 512 bytes (each value as four bytes,
big-endian, in order), and the full signature only for the sets in FULL.

Run it in two throwaway virtual environments, from the repository root:

    python3 -m venv /tmp/hash-ref && /tmp/hash-ref/bin/pip install -r tools/hash-ref/requirements.txt
    python3 -m venv /tmp/hash-ref-1 && /tmp/hash-ref-1/bin/pip install datasketch==1.9.0 numpy==2.5.5
    /tmp/hash-ref/bin/python tools/hash-ref/capture_minhash.py --datasketch-1 /tmp/hash-ref-1/bin/python

Printing a table needs only the first:

    /tmp/hash-ref/bin/python tools/hash-ref/capture_minhash.py --table affine32

Every feature set comes from a list or a formula below, described in
crates/legit-hashes/tests/fixtures/README.md and repeated in the crate's tests/support/mod.rs. The
script stops, writing nothing, when a check fails:

- datasketch isn't 2.0.0, or its default scheme isn't affine32;
- a table in src/ differs from the pairs datasketch draws;
- the script's own few-line implementation of a definition disagrees with datasketch on a set;
- update() one feature at a time and update_batch() give different signatures;
- the default MinHash and an explicit scheme="affine32" give different signatures;
- --datasketch-1 is missing, or datasketch 1.9.0 disagrees with 2.0.0's scheme="legacy" on a set.

Running it again writes the same files, byte for byte.
"""

import argparse
import hashlib
import json
import platform
import re
import string
import struct
import subprocess
import sys
from importlib.metadata import version
from pathlib import Path

import numpy
from datasketch import MinHash

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "crates/legit-hashes/tests/fixtures"
DATASKETCH = "2.0.0"
DATASKETCH_1 = "1.9.0"
NUM_PERM = 128
SEED = 1
MASK32 = (1 << 32) - 1
MASK64 = (1 << 64) - 1
PRIME = (1 << 61) - 1

# The crate's ids, which the reference files name. Each appears here once.
AFFINE32_ID = "minhash-v1"
LEGACY_ID = "minhash-legacy-v1"


# --- The definitions, a second time ---------------------------------------------------------------


def sha1_hash32(feature):
    return struct.unpack("<I", hashlib.sha1(feature).digest()[:4])[0]


def fmix32(h):
    """MurmurHash3's 32-bit finalizer."""
    h ^= h >> 16
    h = (h * 0x85EBCA6B) & MASK32
    h ^= h >> 13
    h = (h * 0xC2B2AE35) & MASK32
    return h ^ (h >> 16)


def own_affine32(features, pairs):
    """minhash-v1 as written in the crate's docs, with Python integers."""
    values = [MASK32] * NUM_PERM
    for feature in features:
        h = fmix32(sha1_hash32(feature))
        for i, (a, b) in enumerate(pairs):
            values[i] = min(values[i], (a * h + b) & MASK32)
    return values


def own_legacy(features, pairs):
    """minhash-legacy-v1 as written in the crate's docs, with Python integers."""
    values = [MASK32] * NUM_PERM
    for feature in features:
        h = sha1_hash32(feature)
        for i, (a, b) in enumerate(pairs):
            values[i] = min(values[i], ((a * h + b) & MASK64) % PRIME & MASK32)
    return values


# --- The two schemes in datasketch ----------------------------------------------------------------


class Scheme:
    def __init__(self, name, crate_id, make, own, source, rust_type, hex_digits, fixture, about_call, notes):
        self.name = name
        self.crate_id = crate_id
        self.make = make
        self.own = own
        self.source = ROOT / "crates/legit-hashes/src" / source
        self.rust_type = rust_type
        self.hex_digits = hex_digits
        self.fixture = FIXTURES / fixture
        self.about_call = about_call
        self.notes = notes

    def permutations(self):
        a, b = self.make().permutations
        return [(int(x), int(y)) for x, y in zip(a, b)]


def default_minhash():
    return MinHash(num_perm=NUM_PERM, seed=SEED)


def legacy_minhash():
    return MinHash(num_perm=NUM_PERM, seed=SEED, scheme="legacy")


AFFINE32 = Scheme(
    "affine32",
    AFFINE32_ID,
    default_minhash,
    own_affine32,
    "minhash.rs",
    "u32",
    8,
    "minhash-affine32.json",
    f"MinHash(num_perm={NUM_PERM}, seed={SEED}), whose scheme is \"affine32\", then update() with each feature",
    {
        "hashfunc": "datasketch.hashfunc.sha1_hash32: the first 4 bytes of SHA-1, little-endian",
        "premix": "MurmurHash3's 32-bit finalizer, datasketch's _fmix(h, 32), once for each feature",
        "permutation": "a * h + b modulo 2^32, a odd",
    },
)
LEGACY = Scheme(
    "legacy",
    LEGACY_ID,
    legacy_minhash,
    own_legacy,
    "minhash_legacy.rs",
    "u64",
    16,
    "minhash-legacy.json",
    f"MinHash(num_perm={NUM_PERM}, seed={SEED}, scheme=\"legacy\"), then update() with each feature",
    {"hashfunc": "datasketch.hashfunc.sha1_hash32: the first 4 bytes of SHA-1, little-endian"},
)
SCHEMES = {scheme.name: scheme for scheme in (AFFINE32, LEGACY)}


def datasketch_signature(scheme, features):
    one = scheme.make()
    for feature in features:
        one.update(feature)
    batch = scheme.make()
    batch.update_batch(features)
    if not numpy.array_equal(one.digest(), batch.digest()):
        raise SystemExit(f"update() and update_batch() disagree under {scheme.name}")
    return [int(v) for v in one.digest()]


def to_hex(values):
    return "".join(f"{v:08x}" for v in values)


def sha1_of_signature(values):
    return hashlib.sha1(b"".join(struct.pack(">I", v) for v in values)).hexdigest()


# --- Feature sets ---------------------------------------------------------------------------------


class SplitMix64:
    def __init__(self, seed):
        self.state = seed & MASK64

    def next_u64(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK64
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK64
        return z ^ (z >> 31)

    def next_u8(self):
        return self.next_u64() >> 56

    def below(self, bound):
        return self.next_u64() % bound

    def feature(self, min_len, max_len):
        length = min_len + self.below(max_len - min_len + 1)
        return bytes(self.next_u8() for _ in range(length))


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


def features_of(spec):
    kind = spec["kind"]
    if kind == "literal":
        return [bytes.fromhex(feature) for feature in spec["hex"]]
    if kind == "text":
        if spec["tokeniser"] == "words-v1":
            return [word.encode() for word in words(spec["text"])]
        return [shingle.encode() for shingle in shingles(spec["text"], spec["size"])]
    if kind == "runs":
        return [bytes([spec["byte"]]) * length for length in spec["lengths"]]
    if kind == "cycle":
        return [bytes(i % 256 for i in range(length)) for length in spec["lengths"]]
    if kind == "random":
        rng = SplitMix64(spec["seed"])
        return [rng.feature(spec["min_len"], spec["max_len"]) for _ in range(spec["count"])]
    if kind == "pool":
        rng = SplitMix64(spec["seed"])
        pool = [rng.feature(1, 8) for _ in range(spec["pool"])]
        return [pool[rng.below(spec["pool"])] for _ in range(spec["count"])]
    if kind == "numbered":
        return [str(n).encode() for n in range(spec["start"], spec["start"] + spec["count"])]
    raise SystemExit(f"unknown kind {kind}")


def fnv1a64_stream(features):
    """FNV-1a over each feature's length, four bytes big-endian, then its bytes."""
    h = 0xCBF29CE484222325
    for feature in features:
        for byte in struct.pack(">I", len(feature)) + feature:
            h = ((h ^ byte) * 0x100000001B3) & MASK64
    return h


def literal(*features):
    return {"kind": "literal", "hex": [f.hex() for f in features]}


def text(value, tokeniser="shingles-v1", size=5):
    spec = {"kind": "text", "tokeniser": tokeniser, "text": value}
    if tokeniser == "shingles-v1":
        spec["size"] = size
    return spec


def random_set(seed, count, min_len=1, max_len=16):
    return {"kind": "random", "seed": seed, "count": count, "min_len": min_len, "max_len": max_len}


SENTENCE = "Stored hashes outlive the code that wrote them, so a definition never changes once released."
PANGRAM = "The quick brown fox jumps over the lazy dog"

SETS = [
    ("empty", literal()),
    ("empty-text", text("")),
    ("one-empty-feature", literal(b"")),
    ("one-byte", literal(b"a")),
    ("one-zero-byte", literal(b"\x00")),
    ("one-word", literal(b"hello")),
    ("the-same-feature-three-times", literal(b"hello", b"hello", b"hello")),
    ("two-features", literal(b"a", b"b")),
    ("two-features-reversed", literal(b"b", b"a")),
    ("two-features-repeated", literal(b"a", b"b", b"a", b"b", b"b")),
    ("case-differs", literal(b"Hello", b"hello", b"HELLO")),
    ("prefixes", literal(b"a", b"ab", b"abc", b"abcd", b"abcde")),
    ("utf-8-latin", literal("Größe".encode(), "crème".encode(), "brûlée".encode())),
    ("utf-8-cjk-and-emoji", literal("東京".encode(), "🙂".encode(), "日本語".encode())),
    ("utf-8-combining", literal("\u00e9".encode(), "e\u0301".encode())),
    ("invalid-utf-8", literal(b"\xff", b"\xfe\xff", b"\xc3\x28", b"\x80", b"\xed\xa0\x80", b"\xf8\x88\x80\x80\x80")),
    ("all-byte-values", literal(*[bytes([i]) for i in range(256)])),
    ("sha-1-block-edges", {"kind": "runs", "byte": 0x61, "lengths": [55, 56, 57, 63, 64, 65, 119, 120, 127, 128, 129]}),
    ("long-feature", {"kind": "cycle", "lengths": [2048]}),
    ("long-and-short", {"kind": "cycle", "lengths": [1, 10240]}),
    ("words-sentence", text(SENTENCE, "words-v1")),
    ("words-pangram", text(PANGRAM, "words-v1")),
    ("shingles-1-pangram", text(PANGRAM, size=1)),
    ("shingles-3-sentence", text(SENTENCE, size=3)),
    ("shingles-5-sentence", text(SENTENCE, size=5)),
    ("shingles-5-sentence-edited", text(SENTENCE.replace("outlive", "outlast"), size=5)),
    ("shingles-5-pangram", text(PANGRAM, size=5)),
    ("shingles-5-short", text("abc", size=5)),
    ("shingles-5-unicode", text("Größe, crème brûlée — 東京 🙂", size=5)),
    ("shingles-9-sentence", text(SENTENCE, size=9)),
    ("shingles-5-whitespace", text("tab\tline\nfeed\x0bvertical\x0cform\rreturn  two  spaces", size=5)),
    ("numbered-1", {"kind": "numbered", "start": 0, "count": 1}),
    ("numbered-10", {"kind": "numbered", "start": 0, "count": 10}),
    ("numbered-100", {"kind": "numbered", "start": 0, "count": 100}),
    ("numbered-1000", {"kind": "numbered", "start": 0, "count": 1000}),
    ("numbered-1000-offset", {"kind": "numbered", "start": 500, "count": 1000}),
    ("numbered-5000", {"kind": "numbered", "start": 0, "count": 5000}),
    ("random-2", random_set(1, 2)),
    ("random-3", random_set(2, 3)),
    ("random-5", random_set(3, 5)),
    ("random-8", random_set(4, 8)),
    ("random-13", random_set(5, 13)),
    ("random-21", random_set(6, 21)),
    ("random-34", random_set(7, 34)),
    ("random-55", random_set(8, 55)),
    ("random-89", random_set(9, 89)),
    ("random-144", random_set(10, 144)),
    ("random-233", random_set(11, 233)),
    ("random-377", random_set(12, 377)),
    ("random-610", random_set(13, 610)),
    ("random-987", random_set(14, 987)),
    ("random-1597", random_set(15, 1597)),
    ("random-2584", random_set(16, 2584)),
    ("random-4181", random_set(17, 4181)),
    ("random-6765", random_set(18, 6765)),
    ("random-10000", random_set(19, 10000)),
    ("random-20000", random_set(20, 20000)),
    ("random-one-byte-features", random_set(21, 300, 1, 1)),
    ("random-empty-and-short-features", random_set(22, 200, 0, 2)),
    ("random-long-features", random_set(23, 40, 100, 400)),
    ("pool-of-8", {"kind": "pool", "seed": 24, "pool": 8, "count": 1000}),
    ("pool-of-50", {"kind": "pool", "seed": 25, "pool": 50, "count": 3000}),
    ("pool-of-1000", {"kind": "pool", "seed": 26, "pool": 1000, "count": 2000}),
    ("pool-of-1", {"kind": "pool", "seed": 27, "pool": 1, "count": 50}),
]

# The sets whose affine32 signature the reference holds in full, beside its SHA-1: the text
# fixtures the crate's freeze guards hold, and a few of every size.
FULL = [
    "empty",
    "one-byte",
    "invalid-utf-8",
    "words-sentence",
    "shingles-5-sentence",
    "shingles-5-unicode",
    "random-20000",
]


# --- The tables -----------------------------------------------------------------------------------


def table_source(scheme, pairs):
    width = scheme.hex_digits
    lines = [f"const PERMUTATIONS: [({scheme.rust_type}, {scheme.rust_type}); {NUM_PERM}] = ["]
    lines += [f"    (0x{a:0{width}x}, 0x{b:0{width}x})," for a, b in pairs]
    lines.append("];")
    return "\n".join(lines)


def committed_table(scheme):
    source = scheme.source.read_text()
    t = scheme.rust_type
    match = re.search(rf"const PERMUTATIONS: \[\({t}, {t}\); 128\] = \[\n(.*?)\n\];", source, re.S)
    if not match:
        raise SystemExit(f"no PERMUTATIONS table in {scheme.source}")
    digits = scheme.hex_digits
    found = re.findall(rf"\(0x([0-9a-f]{{{digits}}}), 0x([0-9a-f]{{{digits}}})\)", match.group(1))
    return [(int(a, 16), int(b, 16)) for a, b in found]


# --- datasketch 1.9.0 -----------------------------------------------------------------------------

CROSS_CHECK = """
import json, sys
from importlib.metadata import version
from datasketch import MinHash
if version("datasketch") != sys.argv[1]:
    raise SystemExit("datasketch isn't " + sys.argv[1])
out = []
for features in json.load(sys.stdin):
    m = MinHash(num_perm=128, seed=1)
    m.update_batch([bytes.fromhex(f) for f in features])
    out.append([int(v) for v in m.digest()])
json.dump(out, sys.stdout)
"""


def cross_check(python, feature_sets):
    sent = json.dumps([[f.hex() for f in features] for features in feature_sets])
    run = subprocess.run([python, "-c", CROSS_CHECK, DATASKETCH_1], input=sent, capture_output=True, text=True)
    if run.returncode != 0:
        raise SystemExit(f"datasketch {DATASKETCH_1} failed: {run.stderr}")
    return json.loads(run.stdout)


# --- Output ---------------------------------------------------------------------------------------


def tools():
    return {"python": platform.python_version(), "datasketch": version("datasketch"), "numpy": version("numpy")}


def entry_base(name, spec, features):
    return {
        "name": name,
        "features": spec,
        "count": len(features),
        "distinct": len(set(features)),
        "fnv1a64": f"{fnv1a64_stream(features):016x}",
    }


def signatures(scheme, feature_sets):
    pairs = scheme.permutations()
    out = []
    for (name, _), features in zip(SETS, feature_sets):
        values = datasketch_signature(scheme, features)
        if scheme.own(features, pairs) != values:
            raise SystemExit(f"the script's own {scheme.crate_id} disagrees with datasketch on {name}")
        out.append(values)
    return out


def legacy_reference(feature_sets, values, old):
    entries = [
        {**entry_base(name, spec, features), "signature": to_hex(v)}
        for (name, spec), features, v in zip(SETS, feature_sets, values)
    ]
    return {
        "about": f"Tier B reference for legit-hashes' {LEGACY.crate_id}. Written by tools/hash-ref/capture_minhash.py; do not edit by hand.",
        "source": "datasketch",
        "tools": tools(),
        "definition": {
            "call": LEGACY.about_call,
            **LEGACY.notes,
            "signature": "the 128 values of digest(), each as 8 hex digits, most significant first",
        },
        "checks": {
            "own_implementation_identical": len(entries),
            "update_and_update_batch_identical": len(entries),
            f"datasketch_{DATASKETCH_1}_identical": len(old),
        },
        "permutations": [[f"{a:016x}", f"{b:016x}"] for a, b in LEGACY.permutations()],
        "entries": entries,
    }


def affine32_reference(feature_sets, values, explicit):
    entries = []
    for (name, _), features, v in zip(SETS, feature_sets, values):
        entry = {"name": name, "fnv1a64": f"{fnv1a64_stream(features):016x}", "sha1": sha1_of_signature(v)}
        if name in FULL:
            entry["signature"] = to_hex(v)
        entries.append(entry)
    return {
        "about": f"Tier B reference for legit-hashes' {AFFINE32.crate_id}. Written by tools/hash-ref/capture_minhash.py; do not edit by hand.",
        "source": "datasketch",
        "tools": tools(),
        "definition": {
            "sets": f"the feature sets of {LEGACY.fixture.name}, by name, in the same order",
            "call": AFFINE32.about_call,
            **AFFINE32.notes,
            "sha1": "the SHA-1 of the 128 values of digest(), each as 4 bytes big-endian, in order",
            "signature": "where given, the 128 values of digest(), each as 8 hex digits, most significant first",
        },
        "checks": {
            "own_implementation_identical": len(entries),
            "update_and_update_batch_identical": len(entries),
            "explicit_affine32_identical": explicit,
        },
        "permutations": [[f"{a:08x}", f"{b:08x}"] for a, b in AFFINE32.permutations()],
        "entries": entries,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--table", choices=sorted(SCHEMES), help="print a scheme's permutation table as Rust")
    parser.add_argument("--datasketch-1", metavar="PYTHON", help=f"cross-check with datasketch {DATASKETCH_1}")
    args = parser.parse_args()

    if version("datasketch") != DATASKETCH:
        raise SystemExit(f"datasketch is {version('datasketch')}, not {DATASKETCH}")
    if default_minhash().scheme != "affine32":
        raise SystemExit(f"datasketch's default scheme is {default_minhash().scheme}, not affine32")
    if args.table:
        scheme = SCHEMES[args.table]
        print(table_source(scheme, scheme.permutations()))
        return
    if not args.datasketch_1:
        raise SystemExit(f"writing the references needs --datasketch-1 PYTHON, an interpreter with datasketch {DATASKETCH_1}")
    for scheme in SCHEMES.values():
        if committed_table(scheme) != scheme.permutations():
            raise SystemExit(f"the table in {scheme.source} isn't the one datasketch draws; print it with --table {scheme.name}")
    if len({name for name, _ in SETS}) != len(SETS):
        raise SystemExit("two sets share a name")
    if not set(FULL) <= {name for name, _ in SETS}:
        raise SystemExit("FULL names a set that isn't in SETS")

    feature_sets = [features_of(spec) for _, spec in SETS]

    legacy = signatures(LEGACY, feature_sets)
    old = cross_check(args.datasketch_1, feature_sets)
    if old != legacy:
        raise SystemExit(f"datasketch {DATASKETCH_1} disagrees with {DATASKETCH} scheme=\"legacy\"")

    affine32 = signatures(AFFINE32, feature_sets)
    explicit = 0
    for features, values in zip(feature_sets, affine32):
        named = MinHash(num_perm=NUM_PERM, seed=SEED, scheme="affine32")
        named.update_batch(features)
        if [int(v) for v in named.digest()] != values:
            raise SystemExit("the default MinHash and scheme=\"affine32\" disagree")
        explicit += 1

    outputs = [
        (LEGACY.fixture, legacy_reference(feature_sets, legacy, old)),
        (AFFINE32.fixture, affine32_reference(feature_sets, affine32, explicit)),
    ]
    for path, reference in outputs:
        path.write_text(json.dumps(reference, indent=1, ensure_ascii=True) + "\n")
        print(f"wrote {path}: {len(reference['entries'])} sets", file=sys.stderr)


if __name__ == "__main__":
    main()
