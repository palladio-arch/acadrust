//! The head of a DWG drawing holds a span of time as days and milliseconds, so
//! one span has several such pairs. One of less than nothing has days below 0 and
//! milliseconds above. The pair comes back as it is stored while nobody changes
//! the span.

mod stored_records;

use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::types::DxfVersion::{
    self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
};
use acadrust::CadDocument;
use stored_records::*;

const FORMATS: [DxfVersion; 8] = [
    AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032,
];
const HALF_A_DAY: i32 = 43_200_000;
const A_DAY: i32 = 2 * HALF_A_DAY;

/// The bits of TDINDWG and TDUSRTIMER, each with its days and milliseconds.
fn spans(pairs: [(i32, i32); 2]) -> Bits {
    let long = |value: i32| match value {
        0 => vec![true, false],
        1..=255 => [vec![false, true], bits_of(&[value as u8])].concat(),
        _ => [vec![false; 2], bits_of(&value.to_le_bytes())].concat(),
    };
    pairs
        .into_iter()
        .flat_map(|(days, milliseconds)| [long(days), long(milliseconds)])
        .flatten()
        .collect()
}

fn place(part: &[u8], sought: &[bool]) -> Option<usize> {
    let bits = bits_of(part);
    bits.windows(sought.len())
        .position(|window| window == sought)
}

fn states(file: &[u8], pairs: [(i32, i32); 2]) -> bool {
    place(&section(file, HEADER), &spans(pairs)).is_some()
}

/// The file with another pair of spans, whose bits are as many.
fn with_spans(file: &[u8], from: [(i32, i32); 2], to: [(i32, i32); 2]) -> Vec<u8> {
    let part = section(file, HEADER);
    let (from, to) = (spans(from), spans(to));
    assert_eq!(from.len(), to.len());
    let at = place(&part, &from).expect("the spans of the source");
    let mut bits = bits_of(&part);
    bits[at..at + to.len()].copy_from_slice(&to);
    let mut changed = bytes_of(&bits);
    // The sum stands behind the values, whose size is stated before them, in the
    // newest formats with another number between.
    let size = i32::from_le_bytes(part[16..20].try_into().unwrap()) as usize;
    let end = [20 + size, 24 + size]
        .into_iter()
        .find(|end| part[*end..end + 2] == crc16(CRC16_SEED, &part[16..*end]).to_le_bytes())
        .expect("the sum of the head");
    let sum = crc16(CRC16_SEED, &changed[16..end]);
    changed[end..end + 2].copy_from_slice(&sum.to_le_bytes());
    with_parts(file, &[(HEADER, &changed)])
}

#[test]
fn a_span_comes_back_in_the_numbers_it_is_stored_in() {
    let usual = [(-1, HALF_A_DAY), (-2, 3 * HALF_A_DAY / 2)];
    // The first span again, in numbers that no save would choose.
    let other = [(-3, 2 * A_DAY + HALF_A_DAY), usual[1]];
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        document.header.total_editing_time = -0.5;
        document.header.user_elapsed_time = -1.25;
        let file = write(&document);
        assert!(
            states(&file, usual),
            "{version:?}: days below 0 and milliseconds above"
        );
        for pairs in [usual, other] {
            let file = if pairs == usual {
                file.clone()
            } else {
                with_spans(&file, usual, other)
            };
            for way in WAYS {
                let mut document = read(&file, way);
                assert_eq!(document.header.total_editing_time, -0.5);
                assert!(
                    states(&write(&document), pairs),
                    "{version:?} {way:?}: unchanged"
                );
                document.header.user_elapsed_time = 1.5;
                assert!(
                    states(&write(&document), [pairs[0], (1, HALF_A_DAY)]),
                    "{version:?} {way:?}: with another timer"
                );
            }
        }
    }
}
