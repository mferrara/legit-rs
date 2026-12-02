//! Freeze guards: the stored hash or signature of each fixture, for each released definition.
//!
//! A failing guard means a released definition changed its output. Fix the code, never the table:
//! applications have these values in their databases. A new definition gets new rows under its
//! own version.

use legit_hashes::{
    Algorithm, Hash, Luma, Rgba, Signature, blockhash_v1, minhash_legacy_v1_shingles, minhash_v1_shingles, pdq_v1,
    shingles_v1, simhash_v1, words_v1,
};

use crate::support::{self, Generator, MINHASHES, MinHash, Rng};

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

/// A colour fixture for `pdq-v1` and `blockhash-v1`, from a generator in `support`.
fn colour_image(name: &str) -> (u32, u32, Generator) {
    match name {
        "noise-64x48" => (64, 48, Generator::Noise(30)),
        "noise-37x23" => (37, 23, Generator::Noise(31)),
        "gradient-300x200" => (300, 200, Generator::Gradient),
        "rings-128x128" => (128, 128, Generator::Rings(50, 70)),
        "checker-33x17" => (33, 17, Generator::Checker(3)),
        "hole-96x96" => (96, 96, Generator::Hole(18, [10, 20, 60, 70])),
        "flat-32x32" => (32, 32, Generator::Flat([128, 128, 128, 255])),
        "dot-1x1" => (1, 1, Generator::Flat([9, 9, 9, 255])),
        other => panic!("no fixture `{other}`"),
    }
}

/// Each colour fixture's stored `pdq-v1` hash and quality, and `blockhash-v1` hash. Each was also
/// checked against Meta's PDQ C++ reference and blockhash-python when it was frozen.
const COLOUR_IMAGES: &[(&str, &str, u8, &str)] = &[
    (
        "noise-64x48",
        "pdq-v1:38db998eab0d5939d4a20b98055c7004f46d38b7b8dc5fd66cbbeed390546265",
        100,
        "blockhash-v1:ebbc14444dad4a7ca9789c19ad761e32eaa9d7b278198159953e9a3b562988d6",
    ),
    (
        "noise-37x23",
        "pdq-v1:3d56c6d2b57e358aac5185974b552a256c7aa3de4a49275022227bbf957891b3",
        100,
        "blockhash-v1:4617144be532f97c21cb7d825dcc6475789df86876c107c3a1962044e2f96fe7",
    ),
    (
        "gradient-300x200",
        "pdq-v1:1551955535559555375795553fff6aaac2286eaacc206aefc8806aafc8986ab2",
        6,
        "blockhash-v1:007f00ff00ff01ff007f00ff00ff01ff007f00ff00ff01ff007f00ff00ff01ff",
    ),
    (
        "rings-128x128",
        "pdq-v1:c73f59ca40baa5ca44ea3926c2edd82106e627c6dab1deb96ac61ac7ca395a31",
        100,
        "blockhash-v1:0001707d45b77bbf0f9057446fbf10e95055506518b96fb610c1475e5554faaa",
    ),
    (
        "checker-33x17",
        "pdq-v1:13af02aa07bbad1403eff84502faad1502fff944ac1516fa12bb46aa16be46be",
        100,
        "blockhash-v1:2db42db42db49249924992496db66db6da5b924992496db66db66db692499249",
    ),
    (
        "hole-96x96",
        "pdq-v1:2e849441fe485f7c21fc539dd7f8171a4310950ab02cb70a27fbfb2fca5196d8",
        100,
        "blockhash-v1:828e3a0dc56a7fd23fc03fc03fc03fc03fc03fc03fc03fc0786299d730e64c6d",
    ),
    (
        "flat-32x32",
        "pdq-v1:000000002c4b11342c4b2c4b0000554b00002c4b113411342c4b585e2c4b017e",
        0,
        "blockhash-v1:0000000000000000000000000000000000000000000000000000000000000000",
    ),
    (
        "dot-1x1",
        "pdq-v1:0000000000000000000000000000000000000000000000000000000000000000",
        0,
        "blockhash-v1:8000000000000000000000000000000000000000000000000000000000000000",
    ),
];

#[test]
fn colour_image_hashes_never_change() -> legit_hashes::Result<()> {
    for &(name, pdq, quality, blockhash) in COLOUR_IMAGES {
        let (width, height, generator) = colour_image(name);
        let pixels = generator.rgba(width, height);
        let image = Rgba::new(width, height, &pixels)?;
        let result = pdq_v1(image);
        assert_eq!(result.hash, pdq.parse::<Hash>()?, "`{name}` under pdq-v1");
        assert_eq!(result.quality, quality, "the quality of `{name}`");
        assert_eq!(
            blockhash_v1(image),
            blockhash.parse::<Hash>()?,
            "`{name}` under blockhash-v1"
        );
        // The same through the algorithm, as an application that stores the id would hash...
        assert_eq!(Algorithm::PdqV1.hash_rgba(image)?.to_string(), pdq);
        assert_eq!(Algorithm::BlockhashV1.hash_rgba(image)?.to_string(), blockhash);
    }
    assert_eq!(COLOUR_IMAGES.len(), 8);
    Ok(())
}

/// Each text fixture's stored `minhash-v1` signature, from shingles of 5 but for `words`. Each is
/// also the signature datasketch's default gave for the same features when it was frozen:
/// `words-sentence`, `shingles-5-sentence` and `shingles-5-unicode` in
/// `fixtures/minhash-affine32.json`.
const V1_SIGNATURES: &[(&str, &str)] = &[
    (
        "words",
        concat!(
            "minhash-v1:",
            "04fb15c802f195541078ce940020ced7157b0ab31b9b6ea802e4c23b12ee0f8d0d1b3de9173d3c2d01627c3c039492940b26d1e012a3bb2a2fb57f0d03d63276",
            "09cf8a9903ee3c1e0b0954932f24ef292d2f9fa1044aa0340bac9e6c0edcdf1902f71acd103c8aae0cbb626707589eff03fad0af0590886f01f75b7c0bc812e1",
            "0d3ebd20041e09790f19ce1e11866dfe35003276037751871fa1292532769e0f0886e6b625761a36107197a232a4b75006326ca801bb3561250fefe409e53945",
            "268e6def0ae1e7f40d52116708bd1aa505e4223b0274c2ff11c368400f2bb7bf0472d8c4082cb20b0d01190d16b13dac1ac2a6750630bc73048551df0c2f2eec",
            "1a823ee604835cca030e10c908e3624f02bcab3a15d43e5b027deeaa135eb7ba00385603065c2470496aa8a724d96c1104164e800155ed9d0b6b677603e20a2e",
            "029e769b1c0c7e920fc863ab21e07fd31e93a1bf0039e2d115f3824b0209afe12131fd4e076131f60011657d03f1785e23baf77b0f5497180ebf61ea0a57ae6e",
            "019a7283239c4b320bb02e3619bc466f194ee6af201abeb900ade8c607b26d060431bf2e4040d02e051271541bb7769c011f8bfa038a384305ba4e880d450243",
            "1eed8fea3e72a8110706e263142c76f11227c36006f17f0b117035340034759c162d17210c67d3a51bf3dd820a663aa20ceb0c4c10c52c8f0f4b33270a86f6c7",
        ),
    ),
    (
        "shingles-5",
        concat!(
            "minhash-v1:",
            "08320225016f42b30c2c33b20ac2ef3f0a14e3ba01faefa300396905008b5a130232374900cb945f019f23950079e1b30008e8ee012cf3fe027bd566024c44bc",
            "0045e81402823a6e08fa2ace00d611320188d4b607ddb94f02bc059f023ea276050f9ad001118fcb00c8e148017059e605e7448100ba6689018af768060b1e3d",
            "030c260306fbf4df033fef69064f168800d6c127028d6551017fc3a0016f41ef03da3cc90104538502a6bbf900aa589603ec8c030c4ba73c01a44ac100142234",
            "002cafb30163b9d40032090400624f36058e38fb00bf63b302dabc7800e83f6107a80c3000ebf34a055d0b370122fff401ae519001124e9c0567cd0d01c3e00f",
            "01f6f22a00b95c6e041bd05c00dee3a2001f7f38015846660036a08c136a979609753cd6042b012a0052a6d0090ede8a040ad20d021d8f15008326000231a2a1",
            "0bd11b1c053c1c5e0011f511021d6f8b04c5ef2b019014d80600b4c900873887026c818401a10e230011657d03f1785e01be6dec0444aa300981e7480100ab0e",
            "0b2f2d120256011800102d4b003a8d8a051753960063dbd300ade8c600cbc5c500630d0f002c52a900a307bf039417a3011f8bfa019aa39e0441c5e60197f9f6",
            "006bb45d05ac646a00c09fac0084c16c007de7bf02d3fcc005f1489003c109000479a5f0011ed0640688eb8d06eaadca06843d7f06edb38f0513cd00024750cf",
        ),
    ),
    (
        "unicode",
        concat!(
            "minhash-v1:",
            "0fd437db11304fcc038b61fa0b2dbfc21d8ccfd0048764cc1e5e9efc05cb88e801dbe4471e4ab54f00135a7e04407679014d5cb106aef5bb1246591705f7d330",
            "041740600fefe0ba03b543800d83b66805ea12b5148917be0dd614c101c7c27a01152b870d42c60d192df70108bddc1801b883250cd8308a182bf409003c0db6",
            "060376c5097e9e5f10a04a1f090d55f5127d019c054dd76e08c340ba0c35f370069db92b14e9b996053c1d161510f0351e5344ea0e84a0200bac20350bdfa42f",
            "054d4b7d00040cad137a549601c91bb111d87a090e18d9ee3e8a0efb05b3219d1964f8e5084126920905b44c0669b54600e1e4240ad1e944032fc539007241d5",
            "075995a6047ac7550248bd0711164e180de2197f051f85820a9fa5670a2b73682613a0f20599f12a0fbca644022ff49003ea876a0dafd66b0e02f1a7022093f8",
            "030ff9fc03c414a50b2610010ce88e2e017e2870028a1e710241faa802fb76141c2a0a5a18a0fe940f1445fc0234bc6a01f91b470ca0162c08e755ff1996be0d",
            "0f6c1f3408eeee8409d5f64411c3dfa80601b15104a0e5c510954e0905ba4c840bb5911404f2bd8b098a8a5e042a9d78055b7d9a0197c9d2120180db091b04e3",
            "007e90c902d61a671e250b54063b7b5d001b0fc21af9fccc0aadf91e079a0095195426df0ddaf64408789b000185e7b10224ab6c0111419303f23b500909f17c",
        ),
    ),
];

/// Each text fixture's stored `minhash-legacy-v1` signature, as for `minhash-v1`. Each is also the
/// signature datasketch's `scheme="legacy"` gave for the same features when it was frozen, in
/// `fixtures/minhash-legacy.json`.
const LEGACY_SIGNATURES: &[(&str, &str)] = &[
    (
        "words",
        concat!(
            "minhash-legacy-v1:",
            "021fc2e805c920e20371d28b15fdad6a081eef15225b08bf074644c91247442102c094f90e9e3f481a07ee45037cefe121318e3d065b8192248e18d71d60d732",
            "1e4c5cb70375223107e606bb46f0ae0b06b310841344d5cf033fb6970208258e163035111e4620b40f3c971d00af5079185b6a3a12428daf0ae07f8c0045633d",
            "0a8856000147787a21c8cba511793e070d51155108b6941b0e564e5d2fe51ffb0df7fe7d08304d0f233ae6de278a6f8804640c2e0ad2b6d70002252a08a57898",
            "052560250df29f4d104fd940053490cd0eab225103b374e30509b02d15daa02e0ab286340993d0b0024b217d369caf7829a331301a1d9fb919c767c300cf74e3",
            "0031a89e19d38e4b0291ea6e0919f108183657ad1adf1b0110fcaf7203a241e31f15156d007174d9271dcae0229490c51378ffb211ad11db03c2499506c02a45",
            "06ab412c0a62f4ee05c5b8411155040803dffa5b016108582b26f381088f02751541adcf046688570d98a8bd1225262d044501a42af8213d1121d9d700ecb1b8",
            "1535b8e90298df92034b94670dae8bfc13b83f10102db009083c335014301a51164329810244eae609599d86037db7510dae82c60610c3c31a00b876163fe092",
            "00fe1e651a40a4e53a4f8be104a44506075a517019529e0204260e9000afcbd5062bb13f109160731f122c6c0a78883a403466440ed51e190468d2c41f6adae8",
        ),
    ),
    (
        "shingles-5",
        concat!(
            "minhash-legacy-v1:",
            "00519964089b46fd0232977e01a3e836092e52b400855fe113edddb60086d90b03f75b1c03c050ff0cf2e77b04727c550389b71f00b8d3680060cc3c00518982",
            "00d245d10a9af2fe00df055700b7fbd0020d874300abb408058f527d042c7d60000efbb80314c93a00d81dfd00af5079033983120199cc3a01812e3c002bc660",
            "0772c864032ad37203970f7b0025b51305bd850b00e50803036b55c204b7fb13036c96cf01b237f600eccf37033b08e1002c596b04e1773a02ed0a2f01196301",
            "0020f3be00586c130175080601c6de4809590f91018a183a0d3ffb8104f1f6cc0239a20e007bcac008b5a4ec005b428f01bf8aa6007366dc060d1da600cf74e3",
            "00271117014e87fa0045f79b00eb68bb06a2052a01f13dfd03d944ad054bab8b06599251003c776d04a74987021ab34800ffede10608efc4018c04a202bce1ec",
            "06ab412c0161006302e1a8050085423c03b6a4dd02fd8b60009ec7f302721ed405306e8b014954a9018f748202a40794022cddc702a4ceb607a5eb5f00ecb1b8",
            "01aee8d00014da44003f7fa500abca860a9c07620534179d017a315103877ba9015bface01b9cd90037fc463010ef97b027674ca03980789005d824d09c41441",
            "00fe1e65043cf85b0151aa9200b3c4240111a11c03b728f4013f54080222ca8e0018999c01e2377a029b756101fce3240556c3440015a9240117f7870b75cfdc",
        ),
    ),
    (
        "unicode",
        concat!(
            "minhash-legacy-v1:",
            "075af8ed00122ae60bf2436a0db6436a04f70b17135dabf100bd9ec01ca1b2b4179305420f6c6ed413b251d50028c4f40dfe6ef70156ff69009b3aaa120a863d",
            "0c98719d0e17d1090f2ac51d0287c530016e04740772da5002af10840852b39400d10b5318eb82a7022fc9150080e1370e11195b00c7f5f70134581a2190ef6a",
            "03cd0fdb07bb9d46013c6d3a03a34fea00b52ace0512965f1969a1ab1868da33066efd5b104abcd91a594f7f03c351600aea34d00aa48267091b8d420b542b61",
            "04134e3708bc0b420992472b1a0f1648025ef73a07932f240f53ca270e9140ee039b905318f377d8017d10ad1abc1272069b7f7400ae9e851ee671151a8cb92b",
            "1e87977e02b59135037f6b67140fb219120e1c8901e84ba328e634df0d84ae940deba2b802d3dc0903401b16024af3290250607001866ff80012b8961c15970c",
            "0150216a0cefb0c8061233360175ee450562a89c08c19a3e10cdd756008fc2d50c2d45ba04fa90e20548b7302c4a72c112de4ccb003f266204d48a370078984b",
            "1710ab2404a1116c097c43a91264adbf21f0e47c187fd24b00a6ccb506a3008a079a4a2824d514da0b44e99a08b4532c18cadfbf090266800661f0f60e0e5fd9",
            "0c4284e503001bf509e547f005c69c510fdd0b0b01fa7da601e0588f0037f9ce03c1518811ccb7181b08d57211e03ab706ce42be274e28111578a995277738d6",
        ),
    ),
];

/// A text fixture under a MinHash definition.
fn signature(minhash: &MinHash, name: &str) -> legit_hashes::Result<Signature> {
    Ok(match name {
        "words" => minhash.of(words_v1(SENTENCE)),
        "shingles-5" => (minhash.shingles)(SENTENCE, 5)?,
        "unicode" => (minhash.shingles)("Größe, crème brûlée — 東京 🙂", 5)?,
        other => panic!("no fixture `{other}`"),
    })
}

#[test]
fn minhash_signatures_never_change() -> legit_hashes::Result<()> {
    let [v1, legacy] = &MINHASHES;
    for (minhash, signatures) in [(v1, V1_SIGNATURES), (legacy, LEGACY_SIGNATURES)] {
        for (name, stored) in signatures {
            let signature = signature(minhash, name)?;
            assert_eq!(signature.to_string(), *stored, "`{name}`");
            assert_eq!(stored.parse::<Signature>()?, signature);
        }
    }
    assert_eq!(
        minhash_v1_shingles("", 5)?.to_string(),
        format!("minhash-v1:{}", "ffffffff".repeat(128))
    );
    assert_eq!(
        minhash_legacy_v1_shingles("", 5)?.to_string(),
        format!("minhash-legacy-v1:{}", "ffffffff".repeat(128))
    );
    Ok(())
}

/// The `minhash-v1` band keys of the `shingles-5` fixture, at 16, 32 and 64 bands.
const V1_BANDS_16: [u64; 16] = [
    0xcec9_ee11_5d93_126f,
    0x0484_b0da_a541_b40b,
    0x8114_d734_41cf_41a0,
    0x47b5_59c0_517c_67cb,
    0x22a6_749d_6cdd_dbde,
    0x79b0_3346_924e_5ae4,
    0xcef7_63de_db30_f3e1,
    0x5fb3_5bd9_6656_ce53,
    0x2511_0113_2171_72f7,
    0xd8ce_deaf_b03b_0cba,
    0x5cdd_e127_3d12_572e,
    0x7e23_db40_7254_ea92,
    0xad30_80d0_8951_7d12,
    0x3ed3_0d66_b575_0c4b,
    0xaa76_c31f_5053_df19,
    0x8a65_1b90_60bb_da8e,
];
const V1_BANDS_32: [u64; 32] = [
    0x146d_3130_97fc_7d6d,
    0x3917_82b6_c7a8_626d,
    0x3ee5_a022_fe25_6ab8,
    0xd7d6_7efb_11f6_e1b8,
    0x2bb9_5204_441f_e38a,
    0x6b1a_0738_f27b_05cc,
    0xe6cd_6c79_a0e4_3f5e,
    0x673f_a42c_5334_5e31,
    0xfb72_1cf6_290a_aeb5,
    0xc64f_e362_ecc5_b825,
    0x1ec4_ff92_04a7_8a7d,
    0xd8c2_08bc_0772_3a04,
    0x8f62_b4ca_8848_c42f,
    0x2aa6_3971_d468_98a4,
    0x5b48_8e9e_ccfc_2bd0,
    0x5cc5_5b97_e03f_0c4f,
    0x965a_4dd2_2443_5ed0,
    0x35b8_f490_5b6a_c2dd,
    0x7eb7_c18b_2ead_40d0,
    0x87ac_a447_57c0_dd21,
    0x3428_0c37_4a69_d5a8,
    0x4fdb_7bb4_ef37_b856,
    0xfc81_3b12_a635_0cb1,
    0x7d53_b9d3_8b6f_68a3,
    0xac18_0888_9b05_cbbd,
    0xb6b7_807f_df90_437b,
    0xcea2_e78a_fb21_123c,
    0x9a57_8985_0190_82de,
    0x4d26_1a0e_e100_4c24,
    0x53e8_6c97_0c11_c82c,
    0x5ddc_1a8d_cd08_3035,
    0x5b3f_1a8b_b5d7_448f,
];
const V1_BANDS_64: [u64; 64] = [
    0x261c_d180_4d30_b143,
    0x5605_ecf3_b32e_ef1a,
    0xf140_c555_4fc2_b95a,
    0x9a02_744e_81f1_fbc4,
    0x308c_2022_2c79_fafc,
    0xa2e4_45ad_1454_0e4f,
    0xa5f2_8602_84ab_54a0,
    0xb6da_b57b_a967_51b8,
    0x3d54_1c28_1ca9_0301,
    0x2799_71c2_66ec_6000,
    0xdc71_ddc2_7c41_f4c6,
    0x088e_2354_9131_e94c,
    0x2271_02f8_1c5a_208a,
    0xc1f7_26fa_787b_8a16,
    0x12c1_f929_d61a_1fd3,
    0x8440_a989_1753_e338,
    0xa958_8ae8_b680_1ef3,
    0x3ee8_8532_1189_5d52,
    0x6fbd_c3ee_462a_7f39,
    0x3954_1fb0_407e_01cf,
    0x3774_966c_8c3b_cf60,
    0xf182_6782_f86a_3faa,
    0x26a7_d916_32f9_714f,
    0x089a_7cca_1556_a18e,
    0x4f0d_0365_f70a_9a5e,
    0x8867_9c31_a2bb_6730,
    0xc909_e431_1ce7_8653,
    0x0367_c32e_1c4d_df9c,
    0x179b_811d_7e80_4753,
    0xd8a2_03b3_79ba_9847,
    0xfdc4_c406_af6f_e3ed,
    0x0327_436f_544e_1f68,
    0x860a_3977_2c7a_0cf5,
    0xa2cb_2cb1_32e4_61bc,
    0x8640_ef1e_7416_5157,
    0x6b0d_ae39_bd96_4af6,
    0xeb33_2c2b_5871_2fa4,
    0x9bf7_92fa_09c3_3df2,
    0x0188_287e_87c5_b0b1,
    0x3a8a_42e3_8362_b980,
    0x8533_03b1_36ca_ba81,
    0x96b9_8934_285e_9cac,
    0x09e4_0a8c_9d48_d7ec,
    0x6d8f_dfff_5c73_b06f,
    0x6d90_29c7_977c_fd97,
    0x87e2_0080_e87e_19dc,
    0xece8_c448_ce93_ced1,
    0xf82e_4216_14a9_0b80,
    0x15aa_8989_6de9_6962,
    0xe6d3_6ecf_e80a_3c42,
    0xc465_432f_87e9_33f5,
    0x258d_0f8e_bdfd_0a33,
    0xbe55_89ac_96f1_26b2,
    0x4732_6bbb_93bc_f779,
    0xdee5_e2b9_8556_449c,
    0x42dd_9b33_25ea_cd1d,
    0xdee2_af0e_6062_a5c6,
    0xd7ea_f0e3_a80b_25d4,
    0x4b75_3b51_474d_3c12,
    0x16d6_4f2f_a4a7_fdaf,
    0x71a2_344c_a392_b7f7,
    0x79c2_1eb2_2407_bd5d,
    0xee1d_dd9a_6789_e0ea,
    0x16fa_79d1_5d3c_7e52,
];

/// The `minhash-legacy-v1` band keys of the `shingles-5` fixture, at 16, 32 and 64 bands.
const LEGACY_BANDS_16: [u64; 16] = [
    0x6b98_6685_0280_b15e,
    0x7c3a_2f88_c461_9a5b,
    0x8f4f_b11c_925d_0682,
    0xc168_4777_e79f_f31b,
    0xf83a_707e_d957_6c67,
    0xae8c_2c95_cd9f_72fd,
    0xc14f_c11d_4afc_56f1,
    0x82ad_ab0a_30e7_23d8,
    0xb51d_b6a3_e968_23e3,
    0x91d3_6a2f_ab22_5857,
    0x7148_4f22_7d0d_a3c7,
    0x7320_c595_39b9_e413,
    0xd680_9473_798f_a1aa,
    0xc8dd_1995_7c11_9f8d,
    0x744c_d103_cb83_60c7,
    0x80b4_f233_b889_42cc,
];

const LEGACY_BANDS_32: [u64; 32] = [
    0x62e3_89d6_506c_6edc,
    0x61e1_fa0b_94cd_3031,
    0x200c_25cb_1b2b_b070,
    0x957f_f6eb_bdeb_bbb8,
    0x96de_ea6e_a49d_b95c,
    0xe6d4_b362_bae8_d40c,
    0x0535_c48c_0a0a_191b,
    0x98fd_9165_b98c_de86,
    0xd5a2_383f_0d25_fa69,
    0xfb67_c95e_dfff_0d9c,
    0x045d_f14b_70de_8a4b,
    0xe35a_657b_e30a_72bb,
    0xe4f8_ba9a_f1f4_5a61,
    0x4938_416d_679f_e8d9,
    0xaa2f_97be_f7b3_9cc0,
    0xe5c5_10a0_e92d_34e1,
    0x93d8_5f51_9969_38f5,
    0x23b6_497f_f9ba_120c,
    0xc743_8bd7_1104_aea2,
    0xef28_7ca0_0b0c_3207,
    0x0588_279d_4b20_be8e,
    0x36e0_03fb_88ba_58aa,
    0x9b5b_f1dc_a015_a28e,
    0x6bf8_57ca_09e9_0f55,
    0xed4e_7f90_0dab_45b6,
    0x1e6a_5272_94d9_a424,
    0x3742_ca89_7e7a_e581,
    0xa0b0_bd3a_8bc4_0eaa,
    0xea1a_2917_3c1f_010b,
    0x3361_7130_3a85_4b67,
    0xac69_bc27_e659_eef8,
    0xa1d2_a00a_009d_7ce1,
];

const LEGACY_BANDS_64: [u64; 64] = [
    0x2e32_21d8_3d3a_30c6,
    0x939a_357f_828d_be10,
    0xfb96_eef8_4785_0683,
    0xe786_663c_bf51_c1de,
    0xa61d_0f65_0c3c_0fcc,
    0x2d4d_ee83_db0b_62ed,
    0x9323_e191_b001_a8d4,
    0x3513_6cb0_e049_44eb,
    0x0932_7be3_7642_6d96,
    0xa97f_7903_1308_fe97,
    0xb992_50e3_7bba_5998,
    0x81e6_3d43_5f45_7574,
    0xa521_f0e4_9390_b0b9,
    0xce13_9d08_09e3_a727,
    0xd117_1dd7_c767_4465,
    0xb0e9_3523_c374_d646,
    0x4abb_ec8e_9808_0307,
    0x66dd_72c3_6494_00ff,
    0xf780_47de_249d_4b4b,
    0xa2cf_38b5_7891_8707,
    0x9acc_179d_f6b1_4304,
    0x40b7_99aa_48bb_d290,
    0x43e6_6147_e5ea_3fac,
    0x98aa_e8a9_5275_3a7d,
    0x6178_7673_4c7b_284b,
    0x2d96_6402_8b70_8b80,
    0x9cf9_c193_915c_7a7b,
    0x8cf3_52c4_3c15_e385,
    0x093c_b240_c96e_7e12,
    0x69b8_043f_3f97_b348,
    0x54bd_7365_1dba_6db9,
    0x6f6b_23c2_2cd2_bdf8,
    0x78f5_3af0_dc44_b7da,
    0xdce5_b33f_da95_99a7,
    0xac05_06eb_7b3e_32d0,
    0xd570_3c2b_26a2_97da,
    0x3dae_c084_acac_9150,
    0x0390_37c0_fb50_66bf,
    0x1aa5_14a2_aa95_7d08,
    0xccda_c3ee_df1f_c9c5,
    0x7204_cb86_986f_26e5,
    0x4c65_e441_6802_4b26,
    0xcf18_fcff_a111_4392,
    0xd6d7_cf28_a6ea_2111,
    0x6974_62c8_16f7_05da,
    0x4d2d_b58c_9a9f_8e47,
    0xee41_d762_3d27_ba83,
    0x040c_6639_62f2_d0cb,
    0x02ab_7afd_268a_f23f,
    0xddcc_eb6b_b2dd_f87d,
    0xc9a5_8834_e1f9_3de5,
    0x9243_2f34_beb2_8c26,
    0x43f9_1aa7_78e4_dd63,
    0x4b18_168c_2ac6_b995,
    0x6e9e_122c_0d81_6ce5,
    0x00c3_3326_6b6d_6acd,
    0x3b4e_bece_a315_570b,
    0xe7d8_e388_6ac8_fd8c,
    0x0f9e_afd0_f878_031c,
    0x6eea_c53c_3288_8d84,
    0x346f_f54d_fbda_d380,
    0x5539_5285_60ca_ddd8,
    0x3eea_7cb3_bf62_354e,
    0xafe9_164a_a143_c08a,
];

#[test]
fn minhash_band_keys_never_change() -> legit_hashes::Result<()> {
    let [v1, legacy] = &MINHASHES;
    let frozen: [(&MinHash, [&[u64]; 3]); 2] = [
        (v1, [&V1_BANDS_16, &V1_BANDS_32, &V1_BANDS_64]),
        (legacy, [&LEGACY_BANDS_16, &LEGACY_BANDS_32, &LEGACY_BANDS_64]),
    ];
    for (minhash, [bands_16, bands_32, bands_64]) in frozen {
        let signature = signature(minhash, "shingles-5")?;
        assert_eq!(signature.band_keys(16)?, bands_16);
        assert_eq!(signature.band_keys(32)?, bands_32);
        assert_eq!(signature.band_keys(64)?, bands_64);
        let signed: Vec<u64> = signature
            .band_keys_i64(32)?
            .into_iter()
            .map(|key| u64::from_be_bytes(key.to_be_bytes()))
            .collect();
        assert_eq!(signed, bands_32);
    }
    Ok(())
}
