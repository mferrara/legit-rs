#!/usr/bin/env python3
"""Print the DCT matrix of legit-hashes' `pdq-v1` as Rust source.

Meta's PDQ C++ reference (pdq/cpp/hashing/pdqhashing.cpp in ThreatExchange) builds a 16x64 matrix
once, at start-up, in double precision, and stores it as floats:

    const float matrix_scale_factor = std::sqrt(2.0 / double{num_cols});
    dct_matrix[i * num_cols + j] = matrix_scale_factor *
        std::cos((M_PI / 2.0 / double{num_cols}) * (i + 1) * (2 * j + 1));

That is: the double sqrt(2 / 64) rounded to a float; the double angle (pi / 2 / 64) * (i + 1),
then times (2j + 1), each product rounded to a double; its cosine as a double; the product of the
float scale and the cosine rounded to a double, then to a float. Python floats are doubles with
the same rounding, so every step but the cosine is computed here exactly as the C++ does. The
cosine of each double angle is computed in 60-digit decimal arithmetic and rounded once to the
nearest double, as a correctly rounded libm gives it.

A libm cosine may be off by an ulp, so the script also checks that the float entry is the same
whether the cosine is rounded down or up: no entry depends on the last bit of the platform's
cosine. capture_pdq_blockhash.py checks the table against the matrix the compiled reference
actually holds.

Run it with any Python 3 and no packages:

    python3 tools/hash-ref/pdq_table.py > table.rs

and replace the `DCT` table in crates/legit-hashes/src/pdq.rs with its output. The table is
frozen with `pdq-v1`: the output must never change.
"""

import math
import struct
from decimal import Decimal, getcontext

getcontext().prec = 60

ROWS = 16
COLUMNS = 64
PI = Decimal("3.14159265358979323846264338327950288419716939937510582097494459230781640628620899")


def to_f32(value):
    """Round a double to the nearest float, ties to even, as a C++ double-to-float conversion does."""
    return struct.unpack("<f", struct.pack("<f", value))[0]


def f32_bits(value):
    return struct.unpack("<I", struct.pack("<f", value))[0]


def decimal_cos(x):
    """cos(x) by its Taylor series, after reducing x to [0, pi]."""
    two_pi = 2 * PI
    x = x % two_pi
    if x > PI:
        x = two_pi - x
    term = Decimal(1)
    total = Decimal(1)
    square = x * x
    i = 0
    while True:
        term = -term * square / ((2 * i + 1) * (2 * i + 2))
        i += 1
        if abs(term) < Decimal(10) ** -58:
            break
        total += term
    return total


def nearest_double(value):
    """The double nearest a Decimal, and the doubles either side of it."""
    guess = float(value)
    candidates = [math.nextafter(guess, -math.inf), guess, math.nextafter(guess, math.inf)]
    best = min(candidates, key=lambda c: abs(Decimal(c) - value))
    return best, math.nextafter(best, -math.inf), math.nextafter(best, math.inf)


def matrix():
    """The 16x64 matrix as float bit patterns, row by row; stops if an entry depends on libm's last bit."""
    scale = to_f32(math.sqrt(2.0 / float(COLUMNS)))
    angle_step = math.pi / 2.0 / float(COLUMNS)
    table = []
    for i in range(ROWS):
        for j in range(COLUMNS):
            angle = (angle_step * float(i + 1)) * float(2 * j + 1)
            cosine, below, above = nearest_double(decimal_cos(Decimal(angle)))
            entry = to_f32(scale * cosine)
            for neighbour in (below, above):
                if to_f32(scale * neighbour) != entry:
                    raise SystemExit(f"entry [{i}][{j}] depends on the last bit of the cosine")
            table.append(f32_bits(entry))
    return table


def main():
    table = matrix()
    print(f"const DCT: [u32; {ROWS * COLUMNS}] = [")
    for row in range(ROWS):
        values = table[row * COLUMNS : (row + 1) * COLUMNS]
        for start in range(0, COLUMNS, 8):
            print("    " + " ".join(f"0x{bits:08x}," for bits in values[start : start + 8]))
    print("];")


if __name__ == "__main__":
    main()
