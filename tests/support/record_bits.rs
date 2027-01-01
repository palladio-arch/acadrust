//! A drawn record taken apart bit by bit, and put together again.
//!
//! The library's own reader gives an invisibility as yes or no, and drops the
//! byte that says the kind of a true colour. A test that a record keeps such a
//! number cannot rest on it. So the values that every drawn record has are
//! read here from the bits, by the format's description, for the formats from
//! AC1018 on. Where they end is held against the library's reader.

#![allow(dead_code, reason = "each test file uses a part of it")]

use crate::dwg_records::{framed, Records};
use acadrust::entities::EntityCommon;
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::types::{Color, LineWeight};
use acadrust::DxfVersion;

/// Bits, read one value after another.
pub struct Bits<'b> {
    bits: &'b [bool],
    pub at: usize,
}

impl<'b> Bits<'b> {
    pub fn new(bits: &'b [bool], at: usize) -> Self {
        Self { bits, at }
    }

    pub fn left(&self) -> usize {
        self.bits.len() - self.at
    }

    pub fn bit(&mut self) -> bool {
        self.at += 1;
        self.bits[self.at - 1]
    }

    /// A number of `count` bits, the highest first.
    pub fn number(&mut self, count: usize) -> u64 {
        (0..count).fold(0, |value, _| value << 1 | u64::from(self.bit()))
    }

    pub fn byte(&mut self) -> u8 {
        self.number(8) as u8
    }

    pub fn bytes(&mut self, count: usize) -> Vec<u8> {
        (0..count).map(|_| self.byte()).collect()
    }

    /// A number of `count` bytes, the lowest first.
    pub fn little(&mut self, count: usize) -> u64 {
        (0..count).fold(0, |value, n| value | self.number(8) << (8 * n))
    }

    pub fn bit_short(&mut self) -> u16 {
        match self.number(2) {
            0 => self.little(2) as u16,
            1 => u16::from(self.byte()),
            2 => 0,
            _ => 256,
        }
    }

    pub fn bit_long(&mut self) -> u32 {
        match self.number(2) {
            0 => self.little(4) as u32,
            1 => u32::from(self.byte()),
            2 => 0,
            _ => panic!("no long begins so"),
        }
    }

    pub fn double(&mut self) -> f64 {
        f64::from_bits(self.little(8))
    }

    pub fn bit_double(&mut self) -> f64 {
        match self.number(2) {
            0 => self.double(),
            1 => 1.0,
            2 => 0.0,
            _ => panic!("no double begins so"),
        }
    }

    /// A reference: its code and what stands behind it.
    pub fn reference(&mut self) -> (u8, u64) {
        let code = self.number(4) as u8;
        let length = self.number(4) as usize;
        (code, self.number(8 * length))
    }
}

/// Bits, written one value after another.
#[derive(Default)]
pub struct Written(pub Vec<bool>);

impl Written {
    pub fn bit(&mut self, value: bool) {
        self.0.push(value);
    }

    pub fn number(&mut self, value: u64, count: usize) {
        self.0.extend((0..count).rev().map(|bit| value >> bit & 1 == 1));
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.number(u64::from(*byte), 8);
        }
    }

    pub fn bit_short(&mut self, value: u16) {
        match value {
            0 => self.number(2, 2),
            256 => self.number(3, 2),
            1..=255 => {
                self.number(1, 2);
                self.number(u64::from(value), 8);
            }
            _ => {
                self.number(0, 2);
                self.bytes(&value.to_le_bytes());
            }
        }
    }

    pub fn bit_long(&mut self, value: u32) {
        match value {
            0 => self.number(2, 2),
            1..=255 => {
                self.number(1, 2);
                self.number(u64::from(value), 8);
            }
            _ => {
                self.number(0, 2);
                self.bytes(&value.to_le_bytes());
            }
        }
    }

    pub fn bit_double(&mut self, value: f64) {
        if value.to_bits() == 0 {
            self.number(2, 2);
        } else if value.to_bits() == 1.0_f64.to_bits() {
            self.number(1, 2);
        } else {
            self.number(0, 2);
            self.bytes(&value.to_le_bytes());
        }
    }

    pub fn reference(&mut self, code: u8, handle: u64) {
        let length = (64 - handle.leading_zeros() as usize).div_ceil(8);
        self.number(u64::from(code), 4);
        self.number(length as u64, 4);
        self.number(handle, 8 * length);
    }
}

/// One reference with this code.
pub fn reference(code: u8, handle: u64) -> Vec<bool> {
    let mut bits = Written::default();
    bits.reference(code, handle);
    bits.0
}

/// The handle that a reference in the record `own` leads to.
pub fn target(own: u64, bits: &[bool]) -> u64 {
    match Bits::new(bits, 0).reference() {
        (6, _) => own + 1,
        (8, _) => own - 1,
        (10, value) => own + value,
        (12, value) => own - value,
        (_, value) => value,
    }
}

/// A colour as it is stored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StoredColor {
    /// The colour's word without the bit for a transparency. Its lowest 13
    /// bits are the index or, beside a true colour, a number of their own.
    pub word: u16,
    /// A true colour's 32 bits. The highest byte says of which kind it is.
    pub long: Option<u32>,
    pub book: Option<u64>,
}

impl StoredColor {
    pub const fn index(index: u16) -> Self {
        Self { word: index, long: None, book: None }
    }

    /// A true colour with a number beside it.
    pub const fn long(long: u32, beside: u16) -> Self {
        Self { word: 0x8000 | beside, long: Some(long), book: None }
    }
}

/// The values that every drawn record states, in their order.
#[derive(Debug, Clone, PartialEq)]
pub struct Common {
    /// The data of the applications, block by block.
    pub data: Vec<(u64, Vec<u8>)>,
    pub picture: Option<Vec<u8>>,
    pub mode: u8,
    pub owner: u64,
    pub reactors: Vec<u64>,
    pub dictionary: Option<u64>,
    pub in_store: bool,
    pub color: StoredColor,
    pub transparency: Option<u32>,
    pub scale: f64,
    pub layer: u64,
    pub line_type: (u8, u64),
    pub material: (u8, u64),
    pub shadow: u8,
    pub plot_style: (u8, u64),
    /// For the whole, for faces and for edges.
    pub visual_styles: [Option<u64>; 3],
    pub invisibility: u16,
    pub line_weight: u8,
}

const TRANSPARENT: u16 = 0x2000;

impl Common {
    /// The values from the word on the owner to the line weight, as a drawn
    /// record has them behind its extended data and its picture, and a
    /// multiline text inside an attribute from its beginning. `next` gives the
    /// handle of the next reference.
    pub fn from_mode(read: &mut Bits<'_>, version: DxfVersion, next: &mut dyn FnMut() -> u64) -> Self {
        Self::with_color_place(read, version, next).0
    }

    /// The same, and the place of the bit at which the colour's word begins.
    fn with_color_place(read: &mut Bits<'_>, version: DxfVersion, next: &mut dyn FnMut() -> u64) -> (Self, usize) {
        let mode = read.number(2) as u8;
        let owner = if mode == 0 { next() } else { 0 };
        let reactors = (0..read.bit_long()).map(|_| next()).collect();
        let dictionary = (!read.bit()).then(&mut *next);
        let in_store = version >= DxfVersion::AC1027 && read.bit();

        let color_at = read.at;
        let word = read.bit_short();
        let is_of_a_book = word & 0x4000 != 0;
        assert!(!is_of_a_book || word & 0x1fff <= 257, "a colour's name in the record");
        let long = (word & 0x8000 != 0 && !is_of_a_book).then(|| read.bit_long());
        let transparency = (word & TRANSPARENT != 0).then(|| read.bit_long());
        let color = StoredColor { word: word & !TRANSPARENT, long, book: is_of_a_book.then(&mut *next) };
        let scale = read.bit_double();
        let layer = next();
        let mut flagged = |read: &mut Bits<'_>| {
            let flags = read.number(2) as u8;
            (flags, if flags == 3 { next() } else { 0 })
        };
        let line_type = flagged(read);
        let (mut material, mut shadow) = ((0, 0), 0);
        if version >= DxfVersion::AC1021 {
            material = flagged(read);
            shadow = read.byte();
        }
        let plot_style = flagged(read);
        let mut visual_styles = [None; 3];
        if version >= DxfVersion::AC1024 {
            visual_styles = [(); 3].map(|()| read.bit().then(&mut *next));
        }
        let invisibility = read.bit_short();
        let line_weight = read.byte();
        let common = Self {
            data: Vec::new(),
            picture: None,
            mode,
            owner,
            reactors,
            dictionary,
            in_store,
            color,
            transparency,
            scale,
            layer,
            line_type,
            material,
            shadow,
            plot_style,
            visual_styles,
            invisibility,
            line_weight,
        };
        (common, color_at)
    }

    /// The same values written, and their references put behind `references`.
    pub fn put_from_mode(&self, version: DxfVersion, main: &mut Written, references: &mut Vec<Vec<bool>>) {
        main.number(u64::from(self.mode), 2);
        if self.mode == 0 {
            references.push(reference(4, self.owner));
        }
        main.bit_long(self.reactors.len() as u32);
        references.extend(self.reactors.iter().map(|reactor| reference(4, *reactor)));
        main.bit(self.dictionary.is_none());
        references.extend(self.dictionary.map(|dictionary| reference(3, dictionary)));
        if version >= DxfVersion::AC1027 {
            main.bit(self.in_store);
        }
        main.bit_short(self.color.word | if self.transparency.is_some() { TRANSPARENT } else { 0 });
        for long in [self.color.long, self.transparency].into_iter().flatten() {
            main.bit_long(long);
        }
        references.extend(self.color.book.map(|book| reference(5, book)));
        main.bit_double(self.scale);
        references.push(reference(5, self.layer));
        let mut flagged = |main: &mut Written, (flags, handle): (u8, u64)| {
            main.number(u64::from(flags), 2);
            if flags == 3 {
                references.push(reference(5, handle));
            }
        };
        flagged(main, self.line_type);
        if version >= DxfVersion::AC1021 {
            flagged(main, self.material);
            main.bytes(&[self.shadow]);
        }
        flagged(main, self.plot_style);
        if version >= DxfVersion::AC1024 {
            for style in self.visual_styles {
                main.bit(style.is_some());
                references.extend(style.map(|style| reference(5, style)));
            }
        }
        main.bit_short(self.invisibility);
        main.bytes(&[self.line_weight]);
    }

    /// What is other than in `wanted`, value by value.
    pub fn other_than(&self, wanted: &Self) -> Vec<String> {
        let mut other = Vec::new();
        macro_rules! hold {
            ($($what:literal: $field:ident;)*) => {$(
                if self.$field != wanted.$field {
                    other.push(format!("the {} {:X?} and not {:X?}", $what, self.$field, wanted.$field));
                }
            )*};
        }
        hold! {
            "extended data": data;
            "picture": picture;
            "mode": mode;
            "owner": owner;
            "reactors": reactors;
            "dictionary": dictionary;
            "mark for the data store": in_store;
            "colour": color;
            "transparency": transparency;
            "line type scale": scale;
            "layer": layer;
            "line type": line_type;
            "material": material;
            "shadow": shadow;
            "plot style": plot_style;
            "visual styles": visual_styles;
            "invisibility": invisibility;
            "line weight": line_weight;
        }
        other
    }

    /// Whether it names the number in that place.
    pub fn names(&self, place: &str, number: u64) -> bool {
        match place {
            "layer" => self.layer == number,
            "line type" => self.line_type == (3, number),
            "material" => self.material == (3, number),
            "plot style" => self.plot_style == (3, number),
            "book colour" => self.color.book == Some(number),
            "visual style" => self.visual_styles.contains(&Some(number)),
            "reactor" => self.reactors.contains(&number),
            _ => panic!("{place}: no such place"),
        }
    }

    /// The numbers of this record, which states every value that a caller can
    /// reach as he left it, in the place of the library's own: what a changed
    /// record is to state whose colour, visibility and line weight nobody
    /// changed. A colour of a book has no such numbers.
    pub fn with_numbers_of(&self, stored: &Self) -> Self {
        let mut wanted = self.clone();
        if self.color.book.is_none() && stored.color.book.is_none() {
            wanted.color = stored.color;
        }
        wanted.invisibility = stored.invisibility;
        wanted.line_weight = stored.line_weight;
        wanted
    }
}

/// A drawn record: what every one has, and its own data as bits.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    version: DxfVersion,
    pub kind: u16,
    pub handle: u64,
    pub common: Common,
    /// The bits behind the common values, up to the references.
    pub own: Vec<bool>,
    /// The references behind the common ones, each as it is stored.
    pub own_references: Vec<Vec<bool>>,
}

/// The bits of a record between its length and its checksum, and how many of
/// them are its references where the length says so.
pub fn record_bits(records: &Records, handle: u64) -> (Vec<bool>, Option<usize>) {
    let bytes = records.bytes(handle);
    let mut start = 2;
    let mut references = None;
    if records.version >= DxfVersion::AC1024 {
        let mut count = 0;
        for shift in (0..).step_by(7) {
            let byte = bytes[start];
            start += 1;
            count |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        references = Some(count);
    }
    let bits = bytes[start..bytes.len() - 2]
        .iter()
        .flat_map(|byte| (0..8_usize).map(move |bit| *byte >> (7 - bit) & 1 == 1))
        .collect();
    (bits, references)
}

/// The bytes of a record from its length to its checksum with 0 for the index
/// beside a true colour, and that index. What stands there differs between a
/// save that knows the stored bytes and one that does not, also where no other
/// bit does. Beside a true colour the word is always written in full, so the
/// index is 13 bits whatever it is and moves nothing behind it. The checksum in
/// the file is held to be right, and is made anew for the bytes given back.
pub fn bytes_without_index(records: &Records, handle: u64) -> (Vec<u8>, u16) {
    assert!(records.checksum_is_right(handle), "{handle:X}: the record's checksum");
    let mut bytes = records.bytes(handle).to_vec();
    let (record, color_at) = Record::with_color_place(records, handle);
    let color = record.common.color;
    if color.long.is_none() {
        return (bytes, 0);
    }
    // The place is counted from behind the record's length. The two bits before
    // the word say that all of it follows, its lower byte first.
    let sum_at = bytes.len() - 2;
    let word_at = 8 * sum_at - record_bits(records, handle).0.len() + color_at + 2;
    // The first three bits of its higher byte are not of the index.
    for bit in (word_at..word_at + 8).chain(word_at + 11..word_at + 16) {
        bytes[bit / 8] &= !(0x80_u8 >> (bit % 8));
    }
    let sum = crc16(CRC16_SEED, &bytes[..sum_at]).to_le_bytes();
    bytes[sum_at..].copy_from_slice(&sum);
    (bytes, color.word & 0x1fff)
}

/// The record's kind, and where its references begin.
pub fn head(read: &mut Bits<'_>, version: DxfVersion, references: Option<usize>) -> (u16, usize) {
    let Some(references) = references else {
        assert!(version < DxfVersion::AC1024);
        let kind = read.bit_short();
        return (kind, read.little(4) as usize);
    };
    let kind = match read.number(2) {
        0 => read.number(8),
        1 => 0x1f0 + read.number(8),
        _ => read.little(2),
    };
    (kind as u16, read.at + read.left() - references)
}

/// The references from the bit place `from` on. Behind the last one less than
/// a byte is filled up.
pub fn references(all: &[bool], from: usize) -> Vec<Vec<bool>> {
    let mut read = Bits::new(all, from);
    let mut references = Vec::new();
    while read.left() >= 8 {
        let start = read.at;
        read.reference();
        references.push(all[start..read.at].to_vec());
    }
    references
}

/// The blocks of data of the applications.
pub fn extended_data(read: &mut Bits<'_>) -> Vec<(u64, Vec<u8>)> {
    let mut blocks = Vec::new();
    loop {
        let size = read.bit_short();
        if size == 0 {
            return blocks;
        }
        let application = read.reference().1;
        blocks.push((application, read.bytes(usize::from(size))));
    }
}

impl Record {
    pub fn of(records: &Records, handle: u64) -> Self {
        Self::with_color_place(records, handle).0
    }

    /// The record, and the place of the colour's word among [`record_bits`].
    fn with_color_place(records: &Records, handle: u64) -> (Self, usize) {
        let version = records.version;
        let (all, count) = record_bits(records, handle);
        let mut read = Bits::new(&all, 0);
        let (kind, end) = head(&mut read, version, count);
        let all_references = references(&all, end);
        let mut used = 0;
        let mut next = || {
            used += 1;
            target(handle, &all_references[used - 1])
        };
        assert_eq!(read.reference().1, handle, "the record's own handle");
        let data = extended_data(&mut read);
        let picture = read.bit().then(|| {
            let size = if version >= DxfVersion::AC1024 {
                let length = read.number(3) as usize;
                read.little(length)
            } else {
                read.little(4)
            };
            read.bytes(size as usize)
        });
        let (common, color_at) = Common::with_color_place(&mut read, version, &mut next);
        let common = Common { data, picture, ..common };

        // The library's reader drops values and yet comes to the same place.
        let (_, library) = records.drawn(handle);
        let places = (library.position_in_bits(), library.handle_start());
        assert_eq!(places, (read.at as i64, end as i64), "{version:?} {handle:X}: the end of the common values");
        let record = Self {
            version,
            kind,
            handle,
            common,
            own: all[read.at..end].to_vec(),
            own_references: all_references[used..].to_vec(),
        };
        (record, color_at)
    }

    /// What the references behind the common ones lead to.
    pub fn own_targets(&self) -> Vec<u64> {
        self.own_references.iter().map(|bits| target(self.handle, bits)).collect()
    }

    /// Whether its own data, behind the common values, is that of `other`.
    pub fn has_own_data_of(&self, other: &Self) -> bool {
        self.own == other.own && self.own_targets() == other.own_targets()
    }

    /// The record as a file holds it.
    pub fn encoded(&self) -> Vec<u8> {
        let common = &self.common;
        let mut main = Written::default();
        let mut all_references = Vec::new();
        let is_long = self.version >= DxfVersion::AC1024;
        let mut size_at = None;
        if is_long {
            assert!(self.kind < 256, "a record of a fixed kind");
            main.number(0, 2);
            main.number(u64::from(self.kind), 8);
        } else {
            main.bit_short(self.kind);
            size_at = Some(main.0.len());
            main.number(0, 32);
        }
        main.reference(0, self.handle);
        for (application, block) in &common.data {
            main.bit_short(block.len() as u16);
            main.reference(5, *application);
            main.bytes(block);
        }
        main.bit_short(0);
        main.bit(common.picture.is_some());
        if let Some(picture) = &common.picture {
            if is_long {
                assert!(picture.len() < 256, "a small picture");
                main.number(1, 3);
                main.bytes(&[picture.len() as u8]);
            } else {
                main.bytes(&(picture.len() as u32).to_le_bytes());
            }
            main.bytes(picture);
        }
        common.put_from_mode(self.version, &mut main, &mut all_references);
        main.0.extend_from_slice(&self.own);
        all_references.extend_from_slice(&self.own_references);
        put_together(self.version, main.0, size_at, &all_references)
    }
}

/// A record of these bits with these references behind them, as a file holds
/// it. Before AC1024 it states at the place `size_at` where they begin.
pub fn put_together(
    version: DxfVersion,
    mut main: Vec<bool>,
    size_at: Option<usize>,
    references: &[Vec<bool>],
) -> Vec<u8> {
    let start = main.len();
    if let Some(at) = size_at {
        let mut size = Written::default();
        size.bytes(&(start as u32).to_le_bytes());
        main.splice(at..at + 32, size.0);
    }
    main.extend(references.iter().flatten());
    while !main.len().is_multiple_of(8) {
        main.push(true);
    }
    let bytes: Vec<u8> =
        main.chunks(8).map(|byte| byte.iter().fold(0, |value, bit| value << 1 | u8::from(*bit))).collect();
    framed(version, &bytes, (main.len() - start) as i64)
}

/// What a caller sets, and what the record is to state then.
pub struct Change {
    pub what: &'static str,
    pub act: fn(&mut EntityCommon),
    /// Whether the record states the caller's value, and no number beside it
    /// that the file had.
    pub is_stated: fn(&Common) -> bool,
}

fn paint(common: &mut EntityCommon, color: Color) {
    common.color = color;
    common.color_book_handle = None;
    common.color_name = None;
}

/// One change after another of the three values that have a number of the
/// file's beside them.
pub const CHANGES: [Change; 7] = [
    Change {
        what: "an index for its colour",
        act: |common| paint(common, Color::Index(6)),
        is_stated: |common| common.color == StoredColor::index(6),
    },
    Change {
        what: "another true colour",
        act: |common| paint(common, Color::Rgb { r: 1, g: 2, b: 3 }),
        is_stated: |common| common.color == StoredColor::long(0xc201_0203, 178),
    },
    Change {
        what: "the layer's colour",
        act: |common| paint(common, Color::ByLayer),
        is_stated: |common| common.color == StoredColor::index(256),
    },
    Change {
        what: "to be hidden",
        act: |common| common.invisible = true,
        is_stated: |common| common.invisibility == 1,
    },
    Change {
        what: "a line weight",
        act: |common| common.line_weight = LineWeight::W0_50,
        is_stated: |common| common.line_weight == 11,
    },
    Change {
        what: "a line weight of nothing",
        act: |common| common.line_weight = LineWeight::W0_00,
        is_stated: |common| common.line_weight == 0,
    },
    Change {
        what: "the block's line weight",
        act: |common| common.line_weight = LineWeight::ByBlock,
        is_stated: |common| common.line_weight == 30,
    },
];
