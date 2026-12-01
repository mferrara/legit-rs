//! Freeze guards: the stored hash of each fixture, for each released definition.
//!
//! A failing guard means a released definition changed its output. Fix the code, never the table:
//! applications have these values in their databases. A new definition gets new rows under its
//! own version.

use legit_hashes::{Algorithm, Hash, Luma, shingles_v1, simhash_v1, words_v1};

use crate::support::{self, Rng};

/// An image fixture: integer formulas only, so it's the same on every platform.
fn image(name: &str) -> (u32, u32, Vec<u8>) {
    match name {
        "noise-64x48" => (64, 48, Rng::new(30).bytes(64 * 48)),
        "noise-37x23" => (37, 23, Rng::new(31).bytes(37 * 23)),
        "noise-5x400" => (5, 400, Rng::new(32).bytes(5 * 400)),
        "gradient-300x200" => (
            300,
            200,
            support::luma(300, 200, |x, y| ((x * 255 / 299 + y * 255 / 199) / 2) as u8),
        ),
        "rings-128x128" => (
            128,
            128,
            support::luma(128, 128, |x, y| {
                ((x.abs_diff(50).pow(2) + y.abs_diff(70).pow(2)) % 256) as u8
            }),
        ),
        "checker-33x17" => (
            33,
            17,
            support::luma(33, 17, |x, y| if (x / 3 + y / 2) % 2 == 0 { 20 } else { 220 }),
        ),
        "flat-32x32" => (32, 32, vec![128; 32 * 32]),
        "dot-1x1" => (1, 1, vec![9]),
        other => panic!("no fixture `{other}`"),
    }
}

/// Each image fixture's stored hash, for each image algorithm.
const IMAGES: &[(&str, &str)] = &[
    ("noise-64x48", "average-v1:f98691abd8225ba1"),
    ("noise-64x48", "difference-v1:a214274aa866ab43"),
    ("noise-64x48", "perceptual-v1:eddc4ad5cb094718"),
    ("noise-37x23", "average-v1:c23347e7f1fb9877"),
    ("noise-37x23", "difference-v1:124a9516af9236ea"),
    ("noise-37x23", "perceptual-v1:ad7109ede3bc7022"),
    ("noise-5x400", "average-v1:df38d8f1cc3b38e4"),
    ("noise-5x400", "difference-v1:32f233033cf3f30c"),
    ("noise-5x400", "perceptual-v1:c998079cf2edb898"),
    ("gradient-300x200", "average-v1:000103070f1f3f7f"),
    ("gradient-300x200", "difference-v1:ffffffffffffffff"),
    ("gradient-300x200", "perceptual-v1:8000000000000000"),
    ("rings-128x128", "average-v1:8ad728ffc47fb8ff"),
    ("rings-128x128", "difference-v1:5455546558a36467"),
    ("rings-128x128", "perceptual-v1:b1518e7131cece71"),
    ("checker-33x17", "average-v1:24db24db24db24db"),
    ("checker-33x17", "difference-v1:9669966996699669"),
    ("checker-33x17", "perceptual-v1:8000000000000000"),
    ("flat-32x32", "average-v1:0000000000000000"),
    ("flat-32x32", "difference-v1:0000000000000000"),
    ("flat-32x32", "perceptual-v1:8000000000000000"),
    ("dot-1x1", "average-v1:0000000000000000"),
    ("dot-1x1", "difference-v1:0000000000000000"),
    ("dot-1x1", "perceptual-v1:8000000000000000"),
];

/// Each text fixture's stored hash.
const TEXTS: &[(&str, &str)] = &[
    ("words", "simhash-v1:b3db4a72f79b0709"),
    ("shingles-3", "simhash-v1:155c8c5bf724879d"),
    ("shingles-5", "simhash-v1:9ebcc11bb0392011"),
    ("weighted", "simhash-v1:823a3c122b9f3578"),
    ("unicode", "simhash-v1:06208d3b6059c31d"),
    ("empty", "simhash-v1:0000000000000000"),
];

const SENTENCE: &str = "Stored hashes outlive the code that wrote them, so a definition never changes once released.";

/// A text fixture.
fn text(name: &str) -> legit_hashes::Result<Hash> {
    Ok(match name {
        "words" => simhash_v1(words_v1(SENTENCE).map(|word| (word, 1))),
        "shingles-3" => simhash_v1(shingles_v1(SENTENCE, 3)?.map(|shingle| (shingle, 1))),
        "shingles-5" => simhash_v1(shingles_v1(SENTENCE, 5)?.map(|shingle| (shingle, 1))),
        "weighted" => simhash_v1([("stored", 5), ("hash", 3), ("frozen", 2), ("version", 1)]),
        "unicode" => simhash_v1(words_v1("Größe, crème brûlée — 東京 🙂").map(|word| (word, 1))),
        "empty" => simhash_v1(words_v1("").map(|word| (word, 1))),
        other => panic!("no fixture `{other}`"),
    })
}

#[test]
fn image_hashes_never_change() -> legit_hashes::Result<()> {
    for (name, stored) in IMAGES {
        let stored: Hash = stored.parse()?;
        let (width, height, pixels) = image(name);
        let hash = stored.algorithm().hash_luma(Luma::new(width, height, &pixels)?)?;
        assert_eq!(hash, stored, "`{name}` under {}", stored.algorithm());
    }
    let algorithms = [Algorithm::AverageV1, Algorithm::DifferenceV1, Algorithm::PerceptualV1];
    for algorithm in algorithms {
        assert_eq!(
            IMAGES
                .iter()
                .filter(|(_, stored)| stored.starts_with(algorithm.id()))
                .count(),
            8
        );
    }
    Ok(())
}

#[test]
fn text_hashes_never_change() -> legit_hashes::Result<()> {
    for (name, stored) in TEXTS {
        assert_eq!(text(name)?.to_string(), *stored, "`{name}`");
    }
    Ok(())
}
