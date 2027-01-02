//! From R2004 on the list of classes has a bit before its first class, mostly 1.
//! It comes back as it is stored in the format of the file.

mod stored_records;

use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::types::DxfVersion::{self, AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::CadDocument;
use stored_records::*;

const FORMATS: [DxfVersion; 5] = [AC1018, AC1021, AC1024, AC1027, AC1032];

/// The list of classes, where its bits begin and where its sum stands, which is
/// behind the values. Their size is stated before them, in the newest formats with
/// another number between.
fn classes(file: &[u8]) -> (Vec<u8>, usize, usize) {
    let part = section(file, CLASSES);
    let size = i32::from_le_bytes(part[16..20].try_into().unwrap()) as usize;
    let start = [20, 24]
        .into_iter()
        .find(|start| {
            let end = start + size;
            part[end..end + 2] == crc16(CRC16_SEED, &part[16..end]).to_le_bytes()
        })
        .expect("the sum of the classes");
    (part, start, start + size)
}

/// The place of the bit: behind the highest number of a class and two bytes, and
/// from R2007 on a length in bits before these.
fn place(version: DxfVersion, part: &[u8], start: usize) -> usize {
    let bits = bits_of(part);
    let length = if version >= AC1021 { 32 } else { 0 };
    let mut walk = Walk::new(&bits, 8 * start + length);
    assert!(walk.short() >= 500, "{version:?}: the number of a class");
    assert_eq!([walk.byte(), walk.byte()], [0, 0], "{version:?}");
    walk.at
}

fn mark(version: DxfVersion, file: &[u8]) -> bool {
    let (part, start, _) = classes(file);
    bits_of(&part)[place(version, &part, start)]
}

#[test]
fn the_bit_before_the_first_class_stays() {
    for version in FORMATS {
        let file = write(&CadDocument::with_version(version));
        assert!(mark(version, &file), "{version:?}: a new drawing");
        let (mut part, start, end) = classes(&file);
        let at = place(version, &part, start);
        part[at / 8] &= !(0x80 >> (at % 8));
        let sum = crc16(CRC16_SEED, &part[16..end]);
        part[end..end + 2].copy_from_slice(&sum.to_le_bytes());
        let source = with_parts(&file, &[(CLASSES, &part)]);
        assert!(!mark(version, &source), "{version:?}: the source");
        for way in WAYS {
            let written = write(&read(&source, way));
            assert!(!mark(version, &written), "{version:?} {way:?}");
            let other = if version == AC1032 { AC1027 } else { AC1032 };
            let written = saved_as(&source, way, other);
            assert!(mark(other, &written), "{version:?} {way:?} as {other:?}");
        }
    }
}
