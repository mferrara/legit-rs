//! GIFs for the GIF limit tests, shared by the allocation test and the unit test that compares
//! the runner's structure walk with the library's: one file with an ICC profile, an XMP block, a
//! comment, a local colour table and two frames, the same file cut at every byte, and the same
//! file with each length byte changed.

/// The ICC profile, XMP and comment data the rich file carries.
const PROFILE_BYTES: usize = 600;
const XMP_BYTES: usize = 300;

fn sub_blocks(out: &mut Vec<u8>, data: &[u8]) {
    for chunk in data.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0);
}

/// `indices` as LZW codes, all literals with a clear code before each, so the code width never
/// grows, then the end code.
fn lzw(min_code_size: u8, indices: &[u8]) -> Vec<u8> {
    let clear = 1u32 << min_code_size;
    let width = u32::from(min_code_size) + 1;
    let (mut out, mut bits, mut count) = (Vec::new(), 0u64, 0u32);
    for code in indices
        .iter()
        .flat_map(|&index| [clear, u32::from(index)])
        .chain([clear + 1])
    {
        bits |= u64::from(code) << count;
        count += width;
        while count >= 8 {
            out.push(bits as u8);
            bits >>= 8;
            count -= 8;
        }
    }
    if count > 0 {
        out.push(bits as u8);
    }
    out
}

/// A 12 × 10 GIF: a four-colour global table, an ICC profile, an XMP block and a comment, then an
/// 8 × 6 first frame at (2, 1) with an eight-colour local table and a transparent index, then an
/// interlaced second frame filling the screen.
pub fn rich() -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&12u16.to_le_bytes());
    out.extend_from_slice(&10u16.to_le_bytes());
    out.extend_from_slice(&[0x81, 0, 0, 250, 250, 250, 200, 40, 40, 30, 160, 60, 20, 20, 120]);
    for (identifier, length) in [(b"ICCRGBG1012", PROFILE_BYTES), (b"XMP DataXMP", XMP_BYTES)] {
        out.extend_from_slice(&[0x21, 0xFF, 11]);
        out.extend_from_slice(identifier);
        let data: Vec<u8> = (0..length).map(|index| (index * 7) as u8).collect();
        sub_blocks(&mut out, &data);
    }
    out.extend_from_slice(&[0x21, 0xFE]);
    sub_blocks(&mut out, b"made from numbers for the tests");
    // The first frame: control extension with transparent index 3, then the descriptor...
    out.extend_from_slice(&[0x21, 0xF9, 4, 0x01, 10, 0, 3, 0]);
    out.push(0x2C);
    for value in [2u16, 1, 8, 6] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.push(0x82);
    for index in 0..8u8 {
        out.extend_from_slice(&[index * 30, 255 - index * 30, index * 11]);
    }
    let first: Vec<u8> = (0..48).map(|index| (index * 5 % 8) as u8).collect();
    out.push(3);
    sub_blocks(&mut out, &lzw(3, &first));
    // ...and the second, interlaced, on the global table.
    out.extend_from_slice(&[0x21, 0xF9, 4, 0x08, 10, 0, 0, 0]);
    out.push(0x2C);
    for value in [0u16, 0, 12, 10] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.push(0x40);
    let second: Vec<u8> = (0..120).map(|index| (index % 4) as u8).collect();
    out.push(2);
    sub_blocks(&mut out, &lzw(2, &second));
    out.push(0x3B);
    out
}

/// The positions in `file`, a whole and well-formed GIF, of every byte that states a length: each
/// sub-block's length byte, each extension's block size, and each packed field whose low bits give
/// a colour table's size.
pub fn length_bytes(file: &[u8]) -> Vec<usize> {
    let table = |flags: u8| {
        if flags & 0x80 == 0 {
            0
        } else {
            3usize << ((flags & 7) + 1)
        }
    };
    let mut positions = vec![10];
    let mut at = 13 + table(file[10]);
    let skip = |positions: &mut Vec<usize>, mut at: usize| loop {
        positions.push(at);
        let length = usize::from(file[at]);
        at += 1 + length;
        if length == 0 {
            return at;
        }
    };
    loop {
        match file[at] {
            0x21 => at = skip(&mut positions, at + 2),
            0x2C => {
                positions.push(at + 9);
                at += 10 + table(file[at + 9]) + 1;
                at = skip(&mut positions, at);
            }
            _ => return positions,
        }
    }
}

/// The rich file whole, then cut at every byte, then with each length byte set to 0, 1, 127, 255
/// and its own value plus one: a name for each, and the bytes.
pub fn variants() -> Vec<(String, Vec<u8>)> {
    let whole = rich();
    let mut all = vec![("whole".to_owned(), whole.clone())];
    for cut in 0..whole.len() {
        all.push((format!("cut at {cut}"), whole[..cut].to_vec()));
    }
    for at in length_bytes(&whole) {
        for value in [0, 1, 127, 255, whole[at].wrapping_add(1)] {
            if value != whole[at] {
                let mut changed = whole.clone();
                changed[at] = value;
                all.push((format!("byte {at} set to {value}"), changed));
            }
        }
    }
    all
}

/// The rich file with its screen, or its first frame, stating a size past the decoder's limit, and
/// both at once, and with a screen whose one side is past the side limit though its area and what
/// it needs to decode are within theirs: files the structure walks must refuse alike.
pub fn oversized() -> Vec<(String, Vec<u8>)> {
    let whole = rich();
    let first = length_bytes(&whole)
        .into_iter()
        .find(|&at| at >= 9 && whole[at - 9] == 0x2C)
        .expect("a descriptor")
        - 9;
    let size = |file: &mut Vec<u8>, at: usize, width: u16, height: u16| {
        file[at..at + 2].copy_from_slice(&width.to_le_bytes());
        file[at + 2..at + 4].copy_from_slice(&height.to_le_bytes());
    };
    let mut screen = whole.clone();
    size(&mut screen, 6, 16_000, 16_000);
    let mut frame = whole;
    size(&mut frame, first + 5, 16_000, 16_000);
    let mut both = screen.clone();
    size(&mut both, first + 5, 16_000, 16_000);
    let mut wide = frame.clone();
    size(&mut wide, 6, 20_000, 10);
    size(&mut wide, first + 5, 8, 6);
    let mut tall = wide.clone();
    size(&mut tall, 6, 12, 20_000);
    vec![
        ("screen of 16,000 × 16,000".to_owned(), screen),
        ("first frame of 16,000 × 16,000".to_owned(), frame),
        ("both".to_owned(), both),
        ("screen of 20,000 × 10".to_owned(), wide),
        ("screen of 12 × 20,000".to_owned(), tall),
    ]
}
