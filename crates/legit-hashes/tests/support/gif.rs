//! A small GIF writer for the tests, so every GIF they read is made here from numbers, and the
//! pixels a correct decoder must give can be worked out independently of any decoder.
//!
//! The LZW data uses no compression: every code is a literal, and a clear code comes often enough
//! that the code width never grows. Any correct decoder reads it.

/// One image of a GIF: where it sits on the screen, its colours and its pixels.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
    /// The frame's own colour table, which replaces the global one for it.
    pub palette: Option<Vec<[u8; 3]>>,
    /// The index the graphic control extension marks transparent.
    pub transparent: Option<u8>,
    /// Write the rows in the GIF's interlaced order; [`Frame::indices`] stays in display order.
    pub interlaced: bool,
    /// The graphic control extension's disposal method, 0 to 3.
    pub disposal: u8,
    /// The frame's delay, in hundredths of a second.
    pub delay: u16,
    /// One colour index a pixel, row by row from the top left, in display order.
    pub indices: Vec<u8>,
}

/// A whole GIF file.
#[derive(Debug, Clone, Default)]
pub struct Gif {
    pub width: u16,
    pub height: u16,
    pub palette: Option<Vec<[u8; 3]>>,
    /// The background colour index the screen descriptor names.
    pub background: u8,
    /// Write a NETSCAPE2.0 loop extension, as animated files carry.
    pub looping: bool,
    /// Application extensions written before the first frame: identifier and data.
    pub applications: Vec<(Vec<u8>, Vec<u8>)>,
    pub frames: Vec<Frame>,
}

/// The table size field for `count` colours: a table holds `2^(field + 1)` entries.
fn table_field(count: usize) -> u8 {
    let mut field = 0;
    while (2usize << field) < count {
        field += 1;
    }
    field
}

/// A colour table padded with black to its stated size.
fn write_table(out: &mut Vec<u8>, palette: &[[u8; 3]]) {
    let field = table_field(palette.len());
    for index in 0..(2usize << field) {
        out.extend_from_slice(palette.get(index).unwrap_or(&[0, 0, 0]));
    }
}

/// Data as sub-blocks of at most 255 bytes, then the terminator.
pub fn sub_blocks(out: &mut Vec<u8>, data: &[u8]) {
    for chunk in data.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0);
}

/// `indices` as LZW codes of `min_code_size + 1` bits, all literals, with a clear code before
/// the table could grow, and the end code last.
pub fn lzw(min_code_size: u8, indices: &[u8]) -> Vec<u8> {
    let clear = 1u32 << min_code_size;
    let width = u32::from(min_code_size) + 1;
    // After a clear code the first literal adds no entry and each later one adds one; stop two
    // short of the entry that would widen the codes, so decoders with or without early change agree.
    let run = (1usize << min_code_size) - 3;
    let mut out = Vec::new();
    let (mut bits, mut count) = (0u64, 0u32);
    let mut put = |code: u32, out: &mut Vec<u8>| {
        bits |= u64::from(code) << count;
        count += width;
        while count >= 8 {
            out.push(bits as u8);
            bits >>= 8;
            count -= 8;
        }
    };
    for chunk in indices.chunks(run.max(1)) {
        put(clear, &mut out);
        for &index in chunk {
            put(u32::from(index), &mut out);
        }
    }
    put(clear + 1, &mut out);
    if count > 0 {
        out.push(bits as u8);
    }
    out
}

/// The rows of a frame of `height` rows in interlaced order: every 8th from 0, every 8th from 4,
/// every 4th from 2, every 2nd from 1.
pub fn interlaced_rows(height: usize) -> Vec<usize> {
    [(0, 8), (4, 8), (2, 4), (1, 2)]
        .into_iter()
        .flat_map(|(start, step)| (start..height).step_by(step))
        .collect()
}

impl Gif {
    /// The file's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        match &self.palette {
            Some(palette) => {
                out.extend_from_slice(&[0xF0 | table_field(palette.len()), self.background, 0]);
                write_table(&mut out, palette);
            }
            None => out.extend_from_slice(&[0x70, self.background, 0]),
        }
        if self.looping {
            out.extend_from_slice(&[0x21, 0xFF, 11]);
            out.extend_from_slice(b"NETSCAPE2.0");
            out.extend_from_slice(&[3, 1, 0, 0, 0]);
        }
        for (identifier, data) in &self.applications {
            out.extend_from_slice(&[0x21, 0xFF, identifier.len() as u8]);
            out.extend_from_slice(identifier);
            sub_blocks(&mut out, data);
        }
        for frame in &self.frames {
            self.write_frame(&mut out, frame);
        }
        out.push(0x3B);
        out
    }

    fn write_frame(&self, out: &mut Vec<u8>, frame: &Frame) {
        let flags = (frame.disposal << 2) | u8::from(frame.transparent.is_some());
        out.extend_from_slice(&[0x21, 0xF9, 4, flags]);
        out.extend_from_slice(&frame.delay.to_le_bytes());
        out.extend_from_slice(&[frame.transparent.unwrap_or(0), 0]);
        out.push(0x2C);
        for value in [frame.left, frame.top, frame.width, frame.height] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        let interlace = if frame.interlaced { 0x40 } else { 0 };
        let table = frame.palette.as_ref().or(self.palette.as_ref());
        match &frame.palette {
            Some(palette) => {
                out.push(0x80 | interlace | table_field(palette.len()));
                write_table(out, palette);
            }
            None => out.push(interlace),
        }
        let colours = table.map_or(2, |table| 2usize << table_field(table.len()));
        let used = frame.indices.iter().copied().max().map_or(0, usize::from) + 1;
        let min_code_size = table_field(colours.max(used)).max(1) + 1;
        let width = usize::from(frame.width);
        let stored: Vec<u8> = if frame.interlaced {
            interlaced_rows(usize::from(frame.height))
                .into_iter()
                .flat_map(|row| frame.indices[row * width..(row + 1) * width].iter().copied())
                .collect()
        } else {
            frame.indices.clone()
        };
        out.push(min_code_size);
        sub_blocks(out, &lzw(min_code_size, &stored));
    }

    /// The RGBA pixels the first frame gives under `decode_rgba_v1`'s rules, worked out from the
    /// numbers: the screen transparent black, the frame drawn at its offset and cut at the
    /// screen's edges, each index its table colour with alpha 255, the transparent index alpha 0
    /// with its colour kept, and an index past the table transparent black.
    pub fn first_frame_rgba(&self) -> Vec<u8> {
        let (width, height) = (usize::from(self.width), usize::from(self.height));
        let mut canvas = vec![0u8; width * height * 4];
        let Some(frame) = self.frames.first() else {
            return canvas;
        };
        let table = frame
            .palette
            .as_ref()
            .or(self.palette.as_ref())
            .expect("a colour table");
        let size = 2usize << table_field(table.len());
        for y in 0..usize::from(frame.height) {
            for x in 0..usize::from(frame.width) {
                let (cx, cy) = (x + usize::from(frame.left), y + usize::from(frame.top));
                if cx >= width || cy >= height {
                    continue;
                }
                let index = frame.indices[y * usize::from(frame.width) + x];
                let pixel = if usize::from(index) >= size {
                    [0, 0, 0, 0]
                } else {
                    let [r, g, b] = *table.get(usize::from(index)).unwrap_or(&[0, 0, 0]);
                    [r, g, b, if frame.transparent == Some(index) { 0 } else { 255 }]
                };
                canvas[(cy * width + cx) * 4..][..4].copy_from_slice(&pixel);
            }
        }
        canvas
    }
}

/// A palette of `count` colours spread over the RGB cube, from a formula.
pub fn palette(count: usize, seed: u8) -> Vec<[u8; 3]> {
    (0..count)
        .map(|index| {
            let index = index as u32 + u32::from(seed);
            [
                (index * 67 % 256) as u8,
                (index * 151 % 256) as u8,
                (255 - index * 29 % 256) as u8,
            ]
        })
        .collect()
}

/// `width × height` indices below `count`: bands and a disc, so the hashes have something to see.
pub fn pattern(width: u16, height: u16, count: u8, seed: u32) -> Vec<u8> {
    let (width, height) = (u32::from(width), u32::from(height));
    (0..height)
        .flat_map(|y| {
            (0..width).map(move |x| {
                let (dx, dy) = (
                    i64::from(x) - i64::from(width / 3),
                    i64::from(y) - i64::from(height / 2),
                );
                let disc = dx * dx + dy * dy < i64::from(width * height / 10);
                let band = (x * 3 + y * 5 + seed) / 7;
                ((if disc { band + 5 } else { band }) % u32::from(count)) as u8
            })
        })
        .collect()
}

/// A frame of `indices` covering the whole of a `width × height` screen.
fn full(width: u16, height: u16, indices: Vec<u8>) -> Frame {
    Frame {
        width,
        height,
        indices,
        ..Frame::default()
    }
}

/// The committed hash fixtures, by name: `tests/fixtures/gif.json` holds what each decodes to.
pub fn fixtures() -> Vec<(&'static str, Gif)> {
    let (width, height) = (64, 48);
    let screen = |frames: Vec<Frame>| Gif {
        width,
        height,
        palette: Some(palette(16, 0)),
        frames,
        ..Gif::default()
    };
    let mut transparent = full(width, height, pattern(width, height, 16, 0));
    transparent.transparent = Some(5);
    let mut interlaced = full(width, height, pattern(width, height, 16, 3));
    interlaced.interlaced = true;
    let offset = Frame {
        left: 10,
        top: 12,
        width: 40,
        height: 20,
        indices: pattern(40, 20, 16, 1),
        ..Frame::default()
    };
    let mut local = full(width, height, pattern(width, height, 64, 2));
    local.palette = Some(palette(64, 90));
    let animation: Vec<Frame> = (0..4u32)
        .map(|step| Frame {
            disposal: 2,
            delay: 10,
            ..full(width, height, pattern(width, height, 16, 40 * step))
        })
        .collect();
    vec![
        ("transparent-index", screen(vec![transparent])),
        ("interlaced", screen(vec![interlaced])),
        (
            "offset-frame",
            Gif {
                // Index 7 is named as the background, which is ignored.
                background: 7,
                ..screen(vec![offset])
            },
        ),
        ("local-table", screen(vec![local])),
        (
            "animated",
            Gif {
                looping: true,
                ..screen(animation)
            },
        ),
    ]
}
