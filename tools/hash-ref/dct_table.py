#!/usr/bin/env python3
"""Print the integer cosine table of legit-hashes' `perceptual-v1` DCT as Rust source.

Entry [k][n] is round(cos(pi * k * (2n + 1) / 64) * 2^40) for k in 0..8 and n in 0..32, rounded
once to the nearest integer, halves away from zero. The cosines are computed in 60-digit decimal
arithmetic from a fixed pi and a Taylor series, so no platform maths library takes part. The
script then checks the table: each entry within 1 of math.cos times 2^40, after reducing the angle
exactly; every row past the first summing to exactly 0; and each row symmetric or antisymmetric
about its middle, as its frequency is even or odd.

Run it with any Python 3 and no packages:

    python3 tools/hash-ref/dct_table.py > table.rs

and replace the `COS` table in crates/legit-hashes/src/perceptual.rs with its output. The table is
frozen with `perceptual-v1`: the output must never change.
"""

import math
from decimal import ROUND_HALF_UP, Decimal, getcontext

getcontext().prec = 60

PI = Decimal("3.14159265358979323846264338327950288419716939937510582097494459230781640628620899")
N = 32
KEPT = 8
SCALE = 2**40


def cos(x):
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


def float_cos(m):
    """cos(pi * m / 64) with math.cos, the angle first reduced exactly to [0, pi / 2]."""
    m %= 4 * N
    if m > 2 * N:
        m = 4 * N - m
    if m > N:
        return -math.cos(math.pi * (2 * N - m) / (2 * N))
    return math.cos(math.pi * m / (2 * N))


def entry(k, n):
    """The table entry: the scaled cosine rounded to the nearest integer, halves away from zero.

    Decimal's ROUND_HALF_UP rounds a half away from zero, whatever the sign.
    """
    scaled = cos(PI * k * (2 * n + 1) / (2 * N)) * SCALE
    return int(scaled.quantize(Decimal(1), rounding=ROUND_HALF_UP))


def table():
    rows = []
    for k in range(KEPT):
        row = []
        for n in range(N):
            value = entry(k, n)
            reference = float_cos(k * (2 * n + 1)) * SCALE
            if abs(value - reference) > 1:
                raise SystemExit(f"entry [{k}][{n}]: {value} is not within 1 of math.cos {reference!r}")
            row.append(value)
        rows.append(row)
    if rows[0] != [SCALE] * N:
        raise SystemExit("row 0 is not 2^40 throughout")
    for k, row in enumerate(rows):
        if k > 0 and sum(row) != 0:
            raise SystemExit(f"row {k} sums to {sum(row)}, not 0")
        sign = -1 if k % 2 else 1
        if any(row[n] != sign * row[N - 1 - n] for n in range(N)):
            raise SystemExit(f"row {k} is not {'anti' if sign < 0 else ''}symmetric")
    return rows


def main():
    print(f"const COS: [[i64; {N}]; {KEPT}] = [")
    for row in table():
        print("    [")
        for value in row:
            print(f"        {value},")
        print("    ],")
    print("];")


if __name__ == "__main__":
    main()
