//! Records, values and the instruction sets.

use legit_hamming::{Cpu, Error, Isa, Records, Value};

#[test]
fn records_keep_rising_ids_and_refuse_one_that_does_not_rise() {
    let mut records = Records::with_ids();
    records.push(5, 1u64).expect("first");
    records.push(9, 2).expect("rises");
    let error = records.push(9, 3).expect_err("equal");
    assert!(matches!(error, Error::IdOrder { previous: 9, id: 9 }));
    assert_eq!(
        error.to_string(),
        "record id `9` isn't above the id before it, `9`; records go in rising id order"
    );
    assert!(matches!(records.push(2, 3), Err(Error::IdOrder { previous: 9, id: 2 })));
    assert_eq!(records.len(), 2);
    assert_eq!(records.ids(), Some(&[5, 9][..]));
    assert_eq!(records.iter().collect::<Vec<_>>(), [(Some(5), 1), (Some(9), 2)]);
}

#[test]
fn a_set_holds_ids_for_every_record_or_for_none() {
    let mut values = Records::<u64>::values_only();
    assert!(matches!(
        values.push(1, 1),
        Err(Error::IdPresence { set_has_ids: false })
    ));
    let mut records = Records::<u64>::with_ids();
    assert!(matches!(
        records.push_value(1),
        Err(Error::IdPresence { set_has_ids: true })
    ));
    assert!(records.is_empty() && values.is_empty());
}

#[test]
fn records_hold_256_bit_values_column_by_column_most_significant_word_first() {
    let records = Records::from_records([(1, [1u64, 2, 3, 4]), (2, [5, 6, 7, 8])]).expect("rise");
    assert_eq!(records.column(0), [1, 5]);
    assert_eq!(records.column(3), [4, 8]);
    assert_eq!(records.value(1), [5, 6, 7, 8]);
    assert_eq!(records.id(0), Some(1));
    assert!(records.heap_bytes() >= 2 * 40);
}

#[test]
fn distance_counts_differing_bits_at_both_widths() {
    assert_eq!(0u64.distance(&u64::MAX), 64);
    assert_eq!(0b1010u64.distance(&0b0110), 2);
    assert_eq!([0u64; 4].distance(&[u64::MAX; 4]), 256);
    assert_eq!([1u64, 0, 0, 1].distance(&[0, 0, 0, 0]), 2);
}

#[test]
fn hex_reads_back_what_it_writes_most_significant_digit_first() {
    let value = [0x0123_4567_89ab_cdefu64, 0, u64::MAX, 1];
    let hex = value.to_hex();
    assert_eq!(hex, "0123456789abcdef0000000000000000ffffffffffffffff0000000000000001");
    assert_eq!(<[u64; 4]>::from_hex(&hex).expect("valid"), value);
    assert_eq!(u64::from_hex("00000000000000FF").expect("valid"), 255);
    assert_eq!(255u64.to_hex(), "00000000000000ff");
}

#[test]
fn hex_of_the_wrong_length_or_with_a_stray_character_is_refused() {
    assert!(matches!(u64::from_hex("ff"), Err(Error::InvalidHex { expected: 16 })));
    assert!(matches!(
        u64::from_hex("+000000000000000"),
        Err(Error::InvalidHex { expected: 16 })
    ));
    assert!(matches!(
        u64::from_hex("000000000000000g"),
        Err(Error::InvalidHex { expected: 16 })
    ));
    let error = <[u64; 4]>::from_hex("00").expect_err("short");
    assert_eq!(error.to_string(), "a value needs exactly 64 hex digits");
}

#[test]
fn values_are_stored_as_little_endian_integers() {
    let mut bytes = Vec::new();
    0x0102_0304_0506_0708u64.write_le(&mut bytes);
    assert_eq!(bytes, [8, 7, 6, 5, 4, 3, 2, 1]);
    let value = [
        0x1111_1111_1111_1111u64,
        0x2222_2222_2222_2222,
        0x3333_3333_3333_3333,
        0x0102_0304_0506_0708,
    ];
    let mut bytes = Vec::new();
    value.write_le(&mut bytes);
    assert_eq!(&bytes[..8], [8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(&bytes[24..], [0x11; 8]);
    assert_eq!(<[u64; 4]>::read_le(&bytes), value);
}

#[test]
fn the_scalar_path_is_always_available_and_the_best_path_for_each_width_is_one_the_cpu_has() {
    assert!(Isa::Scalar.is_available());
    let (best64, best256) = (Isa::best_for::<u64>(), Isa::best_for::<[u64; 4]>());
    assert!(best64.is_available() && best256.is_available());
    if cfg!(target_arch = "aarch64") {
        // Measured on an Apple M2 Pro: NEON wins at 256 bits, the wide NEON kernel at 64.
        assert_eq!(best64, Isa::NeonWide);
        assert_eq!(best256, Isa::Neon);
    } else {
        assert_eq!(best64, best256);
        assert!(!matches!(best64, Isa::Neon | Isa::NeonWide));
    }
    if Isa::Avx512.is_available() {
        assert_eq!(best64, Isa::Avx512);
    }
    let cpu = Cpu::detect();
    assert!(cpu.paths.contains(&Isa::Scalar));
    assert_eq!((cpu.best64, cpu.best256), (best64, best256));
    assert!(cpu.threads >= 1);
    for isa in Isa::ALL {
        assert!(!isa.technique().is_empty());
        assert_eq!(isa.require().is_ok(), isa.is_available(), "{isa}");
        assert_eq!(Isa::from_name(isa.name()), Some(isa));
    }
    assert_eq!(Isa::from_name("avx1024"), None);
}

#[test]
fn asking_for_a_path_the_cpu_lacks_is_an_error() {
    let missing = Isa::ALL
        .into_iter()
        .find(|isa| !isa.is_available())
        .expect("no CPU has both NEON and AVX2");
    let error = missing.require().expect_err("unavailable");
    assert_eq!(
        error.to_string(),
        format!("the `{missing}` instructions aren't available on this CPU or build")
    );
    let records = std::sync::Arc::new(Records::<u64>::values_only());
    assert!(matches!(
        legit_hamming::Scan::with_isa(records, missing),
        Err(Error::IsaUnavailable(_))
    ));
}

#[test]
fn a_set_takes_columns_already_built_and_checks_them() {
    let records =
        Records::<[u64; 4]>::from_columns(Some(vec![1, 2]), vec![vec![1, 5], vec![2, 6], vec![3, 7], vec![4, 8]])
            .expect("valid");
    assert_eq!(records.value(1), [5, 6, 7, 8]);
    assert_eq!(records.id(1), Some(2));
    assert!(matches!(
        Records::<u64>::from_columns(None, vec![vec![1], vec![2]]),
        Err(Error::Columns { words: 1 })
    ));
    assert!(matches!(
        Records::<u64>::from_columns(Some(vec![1, 2]), vec![vec![1]]),
        Err(Error::Columns { words: 1 })
    ));
    assert!(matches!(
        Records::<u64>::from_columns(Some(vec![3, 3]), vec![vec![1, 2]]),
        Err(Error::IdOrder { previous: 3, id: 3 })
    ));
    let error = Records::<[u64; 4]>::from_columns(None, vec![vec![1]]).expect_err("one column");
    assert_eq!(
        error.to_string(),
        "a set needs 4 value columns of one length, and ids of that length if any"
    );
    assert!(
        Records::<u64>::from_columns(None, vec![vec![]])
            .expect("empty")
            .is_empty()
    );
}
