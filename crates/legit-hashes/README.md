# legit-hashes

Similarity hashes of images and text, built to be stored. Each algorithm is a written definition
with a version, and a released definition never changes its output, so a hash computed today
still compares with one computed years later. The crate compares hashes by Hamming distance and
splits them into index keys for finding near matches in a database.

It's a plain Rust library with no framework dependency.

## Installation

```sh
cargo add legit-hashes
```

Add `--features image` to hash PNG and JPEG files, and `--features serde` to serialize hashes.
The crate needs Rust 1.99 or newer.

## Example

An image, from a file or from pixels you already have:

```rust,no_run
use legit_hashes::{Algorithm, Hash, LumaBuf, perceptual_v1};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // From a PNG or JPEG file, with the `image` feature...
    let file = std::fs::read("upload.jpg")?;
    let hash = Algorithm::PerceptualV1.hash_encoded(&file)?;

    // ...or from RGB pixels, three bytes a pixel.
    let (width, height, rgb) = (2, 1, [255, 0, 0, 0, 0, 255]);
    let from_pixels = perceptual_v1(LumaBuf::from_rgb8_v1(width, height, &rgb)?.view());

    // Store the string form; it names the algorithm and its version.
    let stored = hash.to_string(); // "perceptual-v1:…"

    let earlier: Hash = stored.parse()?;
    if from_pixels.distance(&earlier)? <= 8 {
        println!("a near match");
    }
    Ok(())
}
```

Text, from its words or its character shingles:

```rust
use legit_hashes::{shingles_v1, simhash_v1, words_v1};

fn main() -> legit_hashes::Result<()> {
    let first = simhash_v1(words_v1("The quick brown fox jumps over the lazy dog").map(|word| (word, 1)));
    let second = simhash_v1(words_v1("The quick brown fox jumped over the lazy dog").map(|word| (word, 1)));
    println!("{} bits differ", first.distance(&second)?);

    let shingled = simhash_v1(shingles_v1("The quick brown fox", 4)?.map(|shingle| (shingle, 1)));
    println!("{shingled}");
    Ok(())
}
```

## Algorithms

| Id | Bits | Definition | From |
|---|---|---|---|
| `average-v1` | 64 | Reduce to 8×8; a bit is set when its pixel is above the mean. | Krawetz's average hash, as Python ImageHash computes it |
| `difference-v1` | 64 | Reduce to 9×8; a bit is set when a pixel's right neighbour is brighter. | Krawetz's difference hash, as ImageHash computes it |
| `perceptual-v1` | 64 | Reduce to 32×32, take the DCT, keep the 8×8 lowest frequencies; a bit is set when its coefficient is above their median. | The DCT hash of pHash.org and Krawetz, as ImageHash's `phash` computes it |
| `simhash-v1` | 64 | Hash each weighted feature with SipHash-2-4; a bit is set when the weights of features with that bit set outweigh the rest. | Charikar's SimHash, as Manku, Jain and Das Sarma apply it to documents |

The rustdoc of each function holds the full, normative definition. The image hashes read 8-bit
luma, converted from RGB with ITU-R 601-2 weights in the integer form Pillow uses, and reduce it
with an exact area average in integer arithmetic. `perceptual-v1` takes its DCT in exact integer
arithmetic too, with a table of integer cosines. Given the same pixels at the working size (8×8,
9×8 or 32×32), all three give the same bits as ImageHash 4.3.2, and `to_hex` prints the same hex.
The one exception is a `perceptual-v1` coefficient within floating-point rounding of the median in
ImageHash's own arithmetic, which takes the DCT with an FFT: such a bit can go either way there.

ImageHash reduces larger images with a Lanczos filter, so on full-size files the two differ.
`perceptual-v1` is usually identical to ImageHash's `phash`, or within a couple of bits;
`average-v1` commonly differs from `average_hash` by a few bits, and `difference-v1` from `dhash`
by several. So recompute hashes stored by another library rather than mix them with this crate's.

## Stored hashes and versions

The version is part of each algorithm's identity: in the `Algorithm` variant, in every function
name, and in the string form, such as `perceptual-v1:c3f00f3c99a5a55a`.

- A released definition never changes its output, on any platform. Every definition is integer
  arithmetic, with no floating point: the image hashes, the DCT of `perceptual-v1` included, and
  SimHash, which uses SipHash-2-4 with a fixed key, never `std::hash::Hash`.
- A change ships as a new version beside the old one, such as `perceptual-v2`. The old version
  stays, so stored hashes can still be compared with new ones of the same version.
- There's no "latest" or "default" algorithm. Upgrading the crate never changes what an
  application stores.
- Comparing hashes of different algorithms or versions is an error, never a number.
- The two text tokenisers, `words_v1` and `shingles_v1`, are frozen the same way. They use no
  Unicode tables, which change between Rust versions; normalise Unicode or fold case yourself
  before hashing if you need to.

Decoding isn't part of a definition: the definitions start from pixels. A PNG decodes to the same
pixels everywhere, but a JPEG decoder may round differently from another, or from a later version
of itself, so the hash of a JPEG file can move by a few bits when the `image` crate changes.

## Finding near matches

To find stored hashes within distance `d` of a new one, split each hash into `d + 1` keys with
`Hash::chunks`. Two hashes within distance `d` always share at least one key at the same position,
because `d` differing bits can touch at most `d` chunks. Store each key in an indexed integer
column, select the rows that share any key with the query, then check the exact distance:

```sql
-- Within distance 4: five keys of 13, 13, 13, 13 and 12 bits.
CREATE TABLE images (
    id BIGINT PRIMARY KEY,
    phash BIGINT NOT NULL,  -- hash.to_i64()
    k0 INTEGER NOT NULL, k1 INTEGER NOT NULL, k2 INTEGER NOT NULL,
    k3 INTEGER NOT NULL, k4 INTEGER NOT NULL
);
CREATE INDEX images_k0 ON images (k0);
-- ...and one index for each other key.

SELECT id, phash FROM images
WHERE k0 = $1 OR k1 = $2 OR k2 = $3 OR k3 = $4 OR k4 = $5;
```

Read each candidate back with `Hash::from_i64(Algorithm::PerceptualV1, phash)` and keep those whose
`distance` is at most 4. `to_i64` is the same bit pattern as `to_u64`, read as a signed integer, so
it fits a `BIGINT` column. This is multi-index hashing. Fewer, wider keys select fewer candidates,
so use the smallest count the guarantee allows, `d + 1`; more keys find the same matches among
more candidates.

## Choosing a threshold

How many differing bits still mean "the same image" or "the same text" depends on the data: the
kind of images, the edits they go through, the length of the texts and how they're tokenised. This
crate makes no accuracy claim. Measure a threshold on a labelled sample of your own data, for each
algorithm you use.

## Limits

- **Decoding.** The `image` feature decodes at most 16,384 pixels a side **and** at most 256 MiB
  of pixels, which for an 8-bit RGB file is about 89 megapixels. A larger image is refused. To
  hash one, decode it yourself and pass the RGB to `LumaBuf::from_rgb8_v1` or the luma to
  `Luma::new`. GIF and WebP aren't decoded.
- **Hashing isn't a validity check.** A truncated JPEG may decode with its missing part filled in
  and hash without an error.
- **Orientation and alpha.** EXIF orientation isn't applied, and alpha is ignored: a transparent
  pixel counts as its stored colour. Apply the orientation or composite the image first if that
  matters.
- **Geometry.** None of the image hashes survives mirroring, large crops, added borders or
  rotation by more than about a degree. That is the nature of an 8×8 hash.
- **Words.** `words_v1` splits only on ASCII whitespace and punctuation. Text written without
  spaces, such as Chinese or Japanese, isn't split into words, and typographic punctuation such
  as `’` doesn't split either. Use `shingles_v1` for such text, or normalise it first. Case
  folding is ASCII only.
- **Long and short texts.** With `words_v1` and every occurrence counted, long unrelated texts in
  one language land close together, because common words dominate. For long texts prefer
  `shingles_v1` with a size of about 5, or weight and deduplicate the words before hashing.
  SimHash carries little signal for texts under about 50 words.

## Features

| Feature | Enables |
|---|---|
| `image` | `decode_luma_v1` and `Algorithm::hash_encoded`, which decode PNG and JPEG with the `image` crate. Files are limited to 64 MiB, and images to 16,384 pixels a side **and** to what the decoder can hold in 256 MiB, about 89 megapixels of 8-bit RGB; converting to RGB and luma adds at most about 1 GiB more. So a hostile file can't make it allocate without bound. |
| `serde` | `Serialize` and `Deserialize` for `Hash` and `Algorithm`, as their string forms. |

With no features, the only dependency is `siphasher`. Nothing compiles C or downloads anything at
build time.

## Credits

- [Python ImageHash](https://github.com/JohannesBuchner/imagehash), by Johannes Buchner
  (BSD-2-Clause). `average-v1`, `difference-v1` and `perceptual-v1` follow its definitions, and its
  output is the pixel-level reference this crate is tested against.
- Neal Krawetz's articles "Looks Like It" (2011), on the average hash and the DCT hash, and "Kind of
  Like That" (2013), on the difference hash; and [pHash.org](https://www.phash.org) for the DCT
  approach.
- Moses Charikar, "Similarity Estimation Techniques from Rounding Algorithms" (2002), and Gurmeet
  Singh Manku, Arvind Jain and Anish Das Sarma, "Detecting Near-Duplicates for Web Crawling"
  (2007), for SimHash.
- Jean-Philippe Aumasson and Daniel J. Bernstein for SipHash, and the
  [`siphasher`](https://crates.io/crates/siphasher) crate, by Frank Denis.
- Mohammad Norouzi, Ali Punjani and David J. Fleet, "Fast Search in Hamming Space with Multi-Index
  Hashing" (2012), for chunk keys.
- The [`image`](https://crates.io/crates/image) crate, by the image-rs developers, for decoding.

## Why not `image_hasher` or `simhash`?

[`image_hasher`](https://crates.io/crates/image_hasher) and
[`simhash`](https://crates.io/crates/simhash) are good crates. For hashes you compute and compare
within one run of a program, they may be the better choice: `image_hasher` offers more algorithms
today, such as blockhash and double gradient, configurable hash sizes, and a faster resizer.

This crate exists for hashes that are stored. Each definition is written down, versioned and
frozen; it's computed in integer arithmetic only, so it's the same on every platform;
and given the same pixels it's bit-compatible with ImageHash, the most widely used reference. The
established crates follow their own definitions:

- As read in the source of `image_hasher` 3.1.1, it sets a bit when a value is greater than or
  equal to the threshold, its mean hash uses a truncated integer mean, its DCT hash is fed from an
  image twice the hash size (16×16 for 64 bits, where ImageHash uses 32×32), and it resizes with a
  configurable filter.
- `simhash` 0.3.0 hashes features through `std::hash::Hash`, whose output Rust documents as not
  guaranteed to be stable across compiler versions.

## Testing

The tests prove each definition three ways. Tier A checks hand-built buffers against values
worked out by hand, or by a deliberately naive second implementation in the test, such as a direct
DCT with `f64::cos`. Tier B checks buffers at working size against `tests/fixtures/reference.json`,
captured from ImageHash 4.3.2 and Pillow, bit for bit. Tier C hashes procedural images through PNG,
JPEG, resizing and brightness changes, and texts with changed words, against stated bounds that are
regression guards, not accuracy claims. Freeze guards hold the stored hash of fixed fixtures for
every released definition.

```sh
cargo test -p legit-hashes
```

## License

MIT. See [LICENSE.md](LICENSE.md).
