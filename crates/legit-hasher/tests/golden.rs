//! The golden pair: `requests.jsonl` covers every definition, every source kind and every error
//! code, and `expected.jsonl` holds its results byte for byte. Each hash in it is checked against
//! what `legit-hashes` returns for the same input, computed here, not typed by hand.
//!
//! To regenerate both files and `files/` after a deliberate change, run the test with
//! `LEGIT_HASHER_BLESS=1` and review the diff.

use image::{DynamicImage, GrayImage, RgbaImage};
use legit_hashes::{
    Algorithm, Hash, LumaBuf, RgbaBuf, Signature, blockhash_v1, decode_luma_v1, decode_rgba_v1, minhash_legacy_v1,
    minhash_legacy_v1_shingles, minhash_v1, minhash_v1_shingles, pdq_v1, shingles_v1, simhash_v1, words_v1,
};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::support::{self, fixtures, json_lines};

fn options(definitions: &Value) -> Value {
    json!({"format": 1, "definitions": definitions})
}

/// Every image definition, with chunk keys on two of them.
fn every_image_definition() -> Value {
    json!([
        {"id": "average-v1"},
        {"id": "difference-v1", "chunk_keys": 4},
        {"id": "perceptual-v1"},
        {"id": "pdq-v1", "chunk_keys": 16},
        {"id": "blockhash-v1"}
    ])
}

/// The golden requests, one JSON line each, with the malformed lines among them.
fn requests() -> Vec<String> {
    let small = std::fs::read(fixtures().join("files/small.png")).expect("small.png is committed");
    let pdq_and_perceptual = json!([{"id": "pdq-v1"}, {"id": "perceptual-v1"}]);
    let simhash = json!([{"id": "simhash-v1", "tokens": "words"}]);
    let image = |id: &str, path: &str, definitions: &Value| {
        json!({"id": id, "path": format!("files/{path}"), "options": options(definitions)}).to_string()
    };
    let text = |id: Value, text: &str, definitions: Value| {
        json!({"id": id, "text": text, "options": options(&definitions)}).to_string()
    };
    vec![
        image("png-every-image-definition", "scene.png", &every_image_definition()),
        image("jpeg-every-image-definition", "scene.jpg", &every_image_definition()),
        image("jpeg-cut-half-way", "scene-cut.jpg", &pdq_and_perceptual),
        image("jpeg-orientation-ignored", "scene-rotated.jpg", &pdq_and_perceptual),
        json!({"id": "jpeg-orientation-applied", "path": "files/scene-rotated.jpg",
            "options": {"format": 1, "orientation": "apply", "definitions": pdq_and_perceptual}})
        .to_string(),
        image(
            "png-alpha",
            "alpha.png",
            &json!([{"id": "blockhash-v1"}, {"id": "pdq-v1"}, {"id": "average-v1"}]),
        ),
        image(
            "png-grey",
            "grey.png",
            &json!([{"id": "pdq-v1"}, {"id": "difference-v1"}]),
        ),
        image("jpeg-grey", "grey.jpg", &pdq_and_perceptual),
        image(
            "png-grey-alpha",
            "grey-alpha.png",
            &json!([{"id": "blockhash-v1"}, {"id": "average-v1"}]),
        ),
        image("png-sixteen-bit", "sixteen-bit.png", &pdq_and_perceptual),
        image(
            "luma-definitions-only",
            "scene.png",
            &json!([{"id": "average-v1"}, {"id": "difference-v1"}, {"id": "perceptual-v1", "chunk_keys": 5}]),
        ),
        json!({"id": "inline-png", "base64": support::base64(&small), "options": options(&pdq_and_perceptual)})
            .to_string(),
        text(
            json!(42),
            "The quick brown fox jumps over the lazy dog",
            json!([{"id": "simhash-v1", "tokens": "words", "chunk_keys": 4}]),
        ),
        text(
            json!("text-simhash-shingles"),
            "The quick brown fox jumps over the lazy dog",
            json!([{"id": "simhash-v1", "shingle": 4}]),
        ),
        text(
            json!("text-minhash"),
            "your parcel is waiting: confirm your address today",
            json!([{"id": "minhash-v1", "shingle": 5, "band_keys": 16}, {"id": "minhash-legacy-v1", "shingle": 5, "band_keys": 32}]),
        ),
        text(
            json!("text-minhash-words"),
            "your parcel is waiting: confirm your address today",
            json!([{"id": "minhash-v1", "tokens": "words"}, {"id": "minhash-legacy-v1", "tokens": "words"}]),
        ),
        text(
            json!("text-empty"),
            "",
            json!([{"id": "minhash-v1", "shingle": 5, "band_keys": 4}, {"id": "simhash-v1", "tokens": "words"}]),
        ),
        text(
            json!("text-unicode"),
            "Größe: crème brûlée, 東京 ✓",
            json!([{"id": "minhash-v1", "shingle": 3}, {"id": "simhash-v1", "tokens": "words"}]),
        ),
        image(
            "definition-errors-on-an-image",
            "scene.png",
            &json!([
                {"id": "perceptual-v2"},
                {"id": "simhash-v1", "tokens": "words"},
                {"id": "minhash-v1", "shingle": 5},
                {"id": "pdq-v1", "chunk_keys": 3},
                {"id": "average-v1", "shingle": 5},
                {"id": "perceptual-v1", "chunk_keys": 5}
            ]),
        ),
        text(
            json!("definition-errors-on-text"),
            "some text",
            json!([
                {"id": "pdq-v1"},
                {"id": "perceptual-v1"},
                {"id": "minhash-v1"},
                {"id": "minhash-v1", "shingle": 5, "band_keys": 7},
                {"id": "minhash-legacy-v1", "tokens": "sentences"},
                {"id": "simhash-v1", "shingle": 5, "tokens": "words"},
                {"id": "minhash-v1", "shingle": 0},
                {"id": "simhash-v1", "tokens": "words", "chunk_keys": 65},
                {"id": "minhash-v1", "shingle": 5, "bands": 4},
                {"id": "simhash-v1", "shingle": 3}
            ]),
        ),
        image("text-definition-on-an-image", "scene.png", &simhash),
        "this line isn't JSON".to_owned(),
        "[1, 2, 3]".to_owned(),
        json!({"text": "no id", "options": options(&simhash)}).to_string(),
        json!({"id": true, "text": "a boolean id", "options": options(&simhash)}).to_string(),
        json!({"id": "unknown-field", "text": "x", "priority": 1, "options": options(&simhash)}).to_string(),
        json!({"id": "no-source", "options": options(&simhash)}).to_string(),
        json!({"id": "two-sources", "text": "x", "path": "files/scene.png", "options": options(&simhash)}).to_string(),
        json!({"id": "bad-base64", "base64": "not base64!", "options": options(&pdq_and_perceptual)}).to_string(),
        json!({"id": "path-not-a-string", "path": 7, "options": options(&pdq_and_perceptual)}).to_string(),
        String::new(),
        json!({"id": "no-options", "text": "x"}).to_string(),
        json!({"id": "no-format", "text": "x", "options": {"definitions": simhash}}).to_string(),
        json!({"id": "future-format", "text": "x", "options": {"format": 2, "definitions": simhash}}).to_string(),
        json!({"id": "no-definitions", "text": "x", "options": {"format": 1, "definitions": []}}).to_string(),
        json!({"id": "definition-not-an-object", "text": "x", "options": {"format": 1, "definitions": ["pdq-v1"]}})
            .to_string(),
        json!({"id": "unknown-orientation", "path": "files/scene.png",
            "options": {"format": 1, "orientation": "rotate", "definitions": pdq_and_perceptual}})
        .to_string(),
        json!({"id": "unknown-option", "text": "x", "options": {"format": 1, "resize": 500, "definitions": simhash}})
            .to_string(),
        image("missing-file", "missing.png", &pdq_and_perceptual),
        json!({"id": "directory", "path": "files", "options": options(&pdq_and_perceptual)}).to_string(),
        image("too-wide", "too-wide.png", &pdq_and_perceptual),
        image("too-many-decoded-bytes", "too-many-bytes.png", &pdq_and_perceptual),
        image("gif", "gif-bytes.jpg", &pdq_and_perceptual),
        image("webp", "webp-bytes.jpg", &pdq_and_perceptual),
        image("html-saved-as-jpeg", "error-page.jpg", &pdq_and_perceptual),
        image("png-cut-half-way", "broken.png", &pdq_and_perceptual),
        image("empty-file", "empty.jpg", &pdq_and_perceptual),
    ]
}

fn bless() {
    let files = fixtures().join("files");
    std::fs::create_dir_all(&files).expect("files/ is created");
    for (name, bytes) in support::files() {
        std::fs::write(files.join(name), bytes).expect("a fixture is written");
    }
    let requests = requests().join("\n") + "\n";
    std::fs::write(fixtures().join("requests.jsonl"), &requests).expect("requests.jsonl is written");
    let output = support::run(&["run", "--jobs", "2"], requests.as_bytes());
    std::fs::write(fixtures().join("expected.jsonl"), &output.stdout).expect("expected.jsonl is written");
}

fn read(name: &str) -> Vec<u8> {
    std::fs::read(fixtures().join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

#[test]
fn the_golden_requests_give_the_committed_results_byte_for_byte() {
    if std::env::var_os("LEGIT_HASHER_BLESS").is_some() {
        bless();
    }
    let committed = read("requests.jsonl");
    // Compared as JSON, not as text: whether `json!` keeps key order depends on the features
    // other crates turn on for `serde_json`...
    let parse = |line: &str| serde_json::from_str::<Value>(line).unwrap_or_else(|_| Value::String(line.to_owned()));
    let committed_lines: Vec<Value> = String::from_utf8_lossy(&committed).split('\n').map(parse).collect();
    let generated = requests().join("\n") + "\n";
    let generated_lines: Vec<Value> = generated.split('\n').map(parse).collect();
    assert_eq!(
        committed_lines, generated_lines,
        "requests.jsonl is out of date; regenerate it with LEGIT_HASHER_BLESS=1"
    );
    for (name, bytes) in support::files() {
        // The JPEG and PNG encoders may change; the committed files are what the results are of...
        if !name.ends_with(".png") && !name.ends_with(".jpg") {
            assert_eq!(read(&format!("files/{name}")), bytes, "{name} is out of date");
        }
    }
    let output = support::run(&["run", "--jobs", "2"], &committed);
    assert_eq!(output.status.code(), Some(1), "some golden requests fail on purpose");
    let expected = read("expected.jsonl");
    #[cfg(not(feature = "gif"))]
    assert!(
        output.stdout == expected,
        "the results differ from expected.jsonl:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    // A build that decodes GIF gives the same results but for the GIF itself and the decoder it
    // names...
    #[cfg(feature = "gif")]
    {
        let without_gif = |lines: &[u8]| -> Vec<Value> {
            json_lines(lines)
                .into_iter()
                .filter(|result| result["id"] != "gif")
                .map(|mut result| {
                    if let Some(decoders) = result["runner"]["decoders"].as_object_mut() {
                        decoders.remove("gif");
                    }
                    if let Some(error) = result["error"].as_str() {
                        let listed = error.replace("decodes gif, jpeg and png", "decodes jpeg and png");
                        result["error"] = Value::String(listed);
                    }
                    result
                })
                .collect()
        };
        assert_eq!(without_gif(&output.stdout), without_gif(&expected));
        let results = json_lines(&output.stdout);
        let gif = results.iter().find(|result| result["id"] == "gif").expect("a result");
        assert_eq!(gif["decode"]["format"], "gif", "{gif}");
        assert_eq!(gif["runner"]["decoders"]["gif"], legit_hasher::DECODERS.gif);
    }
}

#[test]
fn every_error_code_is_covered_by_the_golden_results() {
    let results = json_lines(&read("expected.jsonl"));
    let mut codes: Vec<String> = results
        .iter()
        .flat_map(|result| {
            let request = result["error_type"].as_str().map(str::to_owned);
            let definitions = result["hashes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|hash| hash["error_type"].as_str().map(str::to_owned));
            request.into_iter().chain(definitions)
        })
        .collect();
    codes.sort();
    codes.dedup();
    let every = [
        "decode_failed",
        "invalid_options",
        "invalid_parameter",
        "invalid_request",
        "no_source",
        "read_failed",
        "too_large",
        "unsupported_definition",
        "wrong_source",
    ];
    // `internal` needs a panic, which the run's own test stages...
    assert_eq!(codes, every);
}

#[test]
fn unsupported_formats_are_named_in_the_error() {
    let results = json_lines(&read("expected.jsonl"));
    let by_id = |id: &str| {
        results
            .iter()
            .find(|result| result["id"] == id)
            .unwrap_or_else(|| panic!("{id} has a result"))
    };
    #[cfg(not(feature = "gif"))]
    let gif = [("gif", "gif")];
    #[cfg(feature = "gif")]
    let gif = [];
    for (id, format) in gif.into_iter().chain([
        ("webp", "webp"),
        ("html-saved-as-jpeg", "html"),
        ("empty-file", "empty"),
    ]) {
        let result = by_id(id);
        assert_eq!(result["error_type"], "decode_failed", "{id}");
        assert_eq!(result["detected_format"], format, "{id}");
        assert!(
            result["error"]
                .as_str()
                .expect("a message")
                .starts_with(&format!("unsupported format: {format}")),
            "{id}: {}",
            result["error"]
        );
    }
    assert_eq!(by_id("png-cut-half-way")["detected_format"], "png");
    assert_eq!(by_id("png-cut-half-way")["error_type"], "decode_failed");
}

/// The RGBA a request's image definitions read: the library's decode, turned by the image crate
/// when the result says the orientation was applied.
fn reference_rgba(bytes: &[u8], applied: Option<u16>) -> RgbaBuf {
    let rgba = decode_rgba_v1(bytes).expect("the fixture decodes");
    let Some(tag) = applied else { return rgba };
    let image = RgbaImage::from_raw(rgba.width(), rgba.height(), rgba.into_pixels()).expect("the sizes agree");
    let turned = turn(DynamicImage::ImageRgba8(image), tag).into_rgba8();
    RgbaBuf::new(turned.width(), turned.height(), turned.into_raw()).expect("valid")
}

fn reference_luma(bytes: &[u8], applied: Option<u16>) -> LumaBuf {
    let luma = decode_luma_v1(bytes).expect("the fixture decodes");
    let Some(tag) = applied else { return luma };
    let image = GrayImage::from_raw(luma.width(), luma.height(), luma.into_pixels()).expect("the sizes agree");
    let turned = turn(DynamicImage::ImageLuma8(image), tag).into_luma8();
    LumaBuf::new(turned.width(), turned.height(), turned.into_raw()).expect("valid")
}

/// Turn an image as EXIF orientation `tag` says, with the image crate's own operations.
pub fn turn(image: DynamicImage, tag: u16) -> DynamicImage {
    match tag {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

fn source_bytes(request: &Value) -> Option<Vec<u8>> {
    if let Some(path) = request["path"].as_str() {
        return std::fs::read(fixtures().join(path)).ok();
    }
    let inline = request["base64"].as_str()?;
    let small = read("files/small.png");
    assert_eq!(inline, support::base64(&small), "the inline request carries small.png");
    Some(small)
}

/// The value, quality and keys `legit-hashes` gives for one definition entry of a request.
fn library_hash(request: &Value, entry: &Value, applied: Option<u16>) -> (String, Option<u8>, Option<Vec<i64>>) {
    let id = entry["id"].as_str().expect("an id");
    let count = |name: &str| entry[name].as_u64().map(|count| count as u32);
    let bit = |hash: Hash| {
        let keys = count("chunk_keys").map(|n| {
            hash.chunks(n)
                .expect("valid count")
                .into_iter()
                .map(|key| key as i64)
                .collect()
        });
        (hash.to_string(), keys)
    };
    let signature = |signature: Signature| {
        let keys = count("band_keys").map(|n| signature.band_keys_i64(n).expect("valid count"));
        (signature.to_string(), None, keys)
    };
    if let Some(text) = request["text"].as_str() {
        let shingle = count("shingle").map(|size| size as usize);
        return match (id, shingle) {
            ("simhash-v1", None) => {
                let (value, keys) = bit(simhash_v1(words_v1(text).map(|word| (word, 1))));
                (value, None, keys)
            }
            ("simhash-v1", Some(size)) => {
                let (value, keys) = bit(simhash_v1(shingles_v1(text, size).expect("size").map(|s| (s, 1))));
                (value, None, keys)
            }
            ("minhash-v1", None) => signature(minhash_v1(words_v1(text))),
            ("minhash-v1", Some(size)) => signature(minhash_v1_shingles(text, size).expect("size")),
            ("minhash-legacy-v1", None) => signature(minhash_legacy_v1(words_v1(text))),
            ("minhash-legacy-v1", Some(size)) => signature(minhash_legacy_v1_shingles(text, size).expect("size")),
            _ => panic!("no text reference for {id}"),
        };
    }
    let bytes = source_bytes(request).expect("an image source");
    let algorithm = Algorithm::from_id(id).expect("an image algorithm");
    match algorithm {
        Algorithm::PdqV1 => {
            let pdq = pdq_v1(reference_rgba(&bytes, applied).view());
            let (value, keys) = bit(pdq.hash);
            (value, Some(pdq.quality), keys)
        }
        Algorithm::BlockhashV1 => {
            let (value, keys) = bit(blockhash_v1(reference_rgba(&bytes, applied).view()));
            (value, None, keys)
        }
        _ => {
            let hash = match applied {
                // Without orientation, the library's own one-call path...
                None => algorithm.hash_encoded(&bytes).expect("hashes"),
                Some(_) => algorithm
                    .hash_luma(reference_luma(&bytes, applied).view())
                    .expect("hashes"),
            };
            let (value, keys) = bit(hash);
            (value, None, keys)
        }
    }
}

#[test]
fn every_golden_hash_is_what_the_library_returns() {
    let requests: Vec<String> = String::from_utf8(read("requests.jsonl"))
        .expect("UTF-8")
        .lines()
        .map(str::to_owned)
        .collect();
    let results = json_lines(&read("expected.jsonl"));
    let mut checked = 0;
    let mut definitions = std::collections::BTreeSet::new();
    for result in &results {
        let line = result["line"].as_u64().expect("every result has its line") as usize;
        let Ok(request) = serde_json::from_str::<Value>(&requests[line - 1]) else {
            continue;
        };
        if result["status"] != "success" {
            continue;
        }
        assert_eq!(result["id"], request["id"], "line {line}");
        let applied = (result["decode"]["orientation_applied"] == true)
            .then(|| result["decode"]["orientation_tag"].as_u64().expect("a tag") as u16);
        if let Some(bytes) = source_bytes(&request) {
            let digest = support::hex(&Sha1::digest(&bytes));
            assert_eq!(result["source"]["sha1"], digest.as_str(), "line {line}");
            assert_eq!(result["source"]["bytes"], bytes.len(), "line {line}");
            if result.get("decode").is_some() {
                let rgba = reference_rgba(&bytes, applied);
                assert_eq!(
                    (result["width"].as_u64(), result["height"].as_u64()),
                    (Some(u64::from(rgba.width())), Some(u64::from(rgba.height()))),
                    "line {line}"
                );
            }
        }
        let entries = request["options"]["definitions"].as_array().expect("definitions");
        let hashes = result["hashes"].as_array().expect("hashes");
        assert_eq!(entries.len(), hashes.len(), "line {line}");
        for (entry, hash) in entries.iter().zip(hashes) {
            assert_eq!(entry["id"], hash["id"]);
            let Some(value) = hash["value"].as_str() else {
                continue;
            };
            let (expected, quality, keys) = library_hash(&request, entry, applied);
            assert_eq!(value, expected, "line {line} {}", entry["id"]);
            assert_eq!(hash["quality"].as_u64().map(|q| q as u8), quality, "line {line}");
            let returned = hash
                .get("chunk_keys")
                .or_else(|| hash.get("band_keys"))
                .map(|keys| serde_json::from_value::<Vec<i64>>(keys.clone()).expect("integer keys"));
            assert_eq!(returned, keys, "line {line} {}", entry["id"]);
            definitions.insert(entry["id"].as_str().expect("id").to_owned());
            checked += 1;
        }
    }
    assert!(checked > 40, "only {checked} hashes were checked");
    let offered: std::collections::BTreeSet<String> = legit_hasher::Definition::ALL
        .iter()
        .map(|definition| definition.id().to_owned())
        .collect();
    assert_eq!(definitions, offered, "the golden file covers every definition");
}

#[test]
fn every_source_kind_and_decode_fact_is_covered() {
    let results = json_lines(&read("expected.jsonl"));
    let by_id = |id: &str| results.iter().find(|result| result["id"] == id).expect("a result");
    assert_eq!(by_id("inline-png")["status"], "success");
    assert_eq!(by_id("png-every-image-definition")["decode"]["format"], "png");
    assert_eq!(by_id("jpeg-every-image-definition")["decode"]["truncated"], false);
    assert_eq!(by_id("jpeg-cut-half-way")["status"], "success");
    assert_eq!(by_id("jpeg-cut-half-way")["decode"]["truncated"], true);
    let ignored = by_id("jpeg-orientation-ignored");
    let applied = by_id("jpeg-orientation-applied");
    assert_eq!(ignored["decode"]["orientation_tag"], 6);
    assert_eq!(ignored["decode"]["orientation_applied"], false);
    assert_eq!(applied["decode"]["orientation_applied"], true);
    assert_eq!(
        (ignored["width"].as_u64(), ignored["height"].as_u64()),
        (Some(48), Some(32))
    );
    assert_eq!(
        (applied["width"].as_u64(), applied["height"].as_u64()),
        (Some(32), Some(48))
    );
    assert_eq!(by_id("text-empty")["hashes"][0]["empty"], true);
    assert_eq!(by_id("text-minhash")["hashes"][0]["empty"], false);
    // A text definition on an image reads the bytes but decodes nothing...
    let text_on_image = by_id("text-definition-on-an-image");
    assert_eq!(text_on_image["status"], "success");
    assert!(text_on_image["source"]["sha1"].is_string());
    assert!(text_on_image.get("decode").is_none());
    assert!(results.iter().any(|result| result["id"] == 42));
    assert!(results.iter().any(|result| result["id"].is_null()));
}

/// The golden requests with the given flags, as lines.
pub fn golden_output(args: &[&str]) -> Vec<u8> {
    let output = support::run(args, &read("requests.jsonl"));
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
