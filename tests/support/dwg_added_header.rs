use acadrust::document::HeaderVariables;
use acadrust::io::dwg::{crc::{crc16, CRC16_SEED}, dwg_stream_writers::DwgBitWriter, DwgVersion};
use acadrust::DxfVersion;
use std::ops::Range;

fn bits(bytes: &[u8], count: usize) -> Vec<bool> {
    (0..count).map(|i| bytes[i / 8] & (0x80 >> (i % 8)) != 0).collect()
}

fn encoded(version: DxfVersion, write: impl FnOnce(&mut DwgBitWriter)) -> Vec<bool> {
    let mut writer = DwgBitWriter::new(DwgVersion::from_dxf_version(version).unwrap(), version);
    write(&mut writer);
    let count = writer.position_in_bits() as usize;
    bits(&writer.into_bytes(), count)
}

fn extent_range(payload: &[bool], version: DxfVersion, h: &HeaderVariables) -> Range<usize> {
    // The insertion base precedes the two extent corners and the four raw
    // limits follow them. Include these unchanged neighbors to disambiguate
    // short encodings, especially zero-valued corners.
    let left = encoded(version, |w| w.write_3bit_double(h.model_space_insertion_base));
    let corners = encoded(version, |w| {
        w.write_3bit_double(h.model_space_extents_min);
        w.write_3bit_double(h.model_space_extents_max);
    });
    let right = encoded(version, |w| {
        for x in [h.model_space_limits_min.x, h.model_space_limits_min.y,
                  h.model_space_limits_max.x, h.model_space_limits_max.y] {
            w.write_raw_double(x);
        }
        w.write_bit_double(h.elevation);
        w.write_3bit_double(h.model_space_ucs_origin);
        w.write_3bit_double(h.model_space_ucs_x_axis);
        w.write_3bit_double(h.model_space_ucs_y_axis);
    });
    let needle: Vec<_> = left.iter().chain(&corners).chain(&right).copied().collect();
    // Model-space values follow the paper-space values, which can have the
    // same encoding when both spaces use the same defaults.
    let at = payload.windows(needle.len()).rposition(|window| window == needle)
        .expect("model extent fields within the written header") + left.len();
    at..at + corners.len()
}

fn frame(section: &[u8], start: usize) -> (&[u8], &[u8]) {
    let length = u32::from_le_bytes(section[16..20].try_into().unwrap()) as usize;
    let end = start + length;
    let crc = u16::from_le_bytes(section[end..end + 2].try_into().unwrap());
    assert_eq!(crc16(CRC16_SEED, &section[16..end]), crc, "HEADER checksum");
    (&section[start..end], &section[end + 2..])
}

pub fn check(
    before: &[u8], after: &[u8], version: DxfVersion, maintenance: u8,
    old: &HeaderVariables, new: &HeaderVariables, context: &str,
) {
    let start = if DwgVersion::has_section_extra_rl(version, maintenance) { 24 } else { 20 };
    assert_eq!(&before[..16], &after[..16], "{context}: HEADER start marker");
    assert_eq!(&before[20..start], &after[20..start], "{context}: HEADER extra length word");
    let (before, before_tail) = frame(before, start);
    let (after, after_tail) = frame(after, start);
    assert_eq!(before_tail, after_tail, "{context}: HEADER end marker and trailer");
    let split = version >= DxfVersion::AC1021;
    let main_start = if split { 32 } else { 0 };
    let old_data = bits(before, before.len() * 8);
    let new_data = bits(after, after.len() * 8);
    let extents_changed = (old.model_space_extents_min, old.model_space_extents_max)
        != (new.model_space_extents_min, new.model_space_extents_max);
    let (old_extents, new_extents) = if extents_changed {
        (extent_range(&old_data, version, old), extent_range(&new_data, version, new))
    } else {
        (old_data.len()..old_data.len(), new_data.len()..new_data.len())
    };
    let old_seed = encoded(version, |w| w.write_handle_undefined(old.handle_seed));
    let new_seed = encoded(version, |w| w.write_handle_undefined(new.handle_seed));
    let head = &old_data[main_start..old_extents.start];
    let written_head = &new_data[main_start..new_extents.start];
    let unchanged = head.iter().zip(written_head).take_while(|(a, b)| a == b).count();
    assert!(head.windows(old_seed.len()).enumerate().any(|(at, value)| {
        at <= unchanged && unchanged < at + old_seed.len().max(new_seed.len())
            && value == old_seed && written_head.get(at..at + new_seed.len()) == Some(&new_seed)
            && head[at + old_seed.len()..] == written_head[at + new_seed.len()..]
    }), "{context}: only HANDSEED may change before the model extents");
    if split {
        let length = |data: &[u8]| i64::from(u32::from_le_bytes(data[..4].try_into().unwrap()));
        assert_eq!(length(after) - length(before), new_extents.end as i64 - old_extents.end as i64,
            "{context}: offset to HEADER references follows the changed fields");
    }
    let tail = &old_data[old_extents.end..];
    let written_tail = &new_data[new_extents.end..];
    let common = tail.len().min(written_tail.len());
    assert!(tail[..common] == written_tail[..common]
        && tail.len().abs_diff(written_tail.len()) < 8
        && !tail[common..].iter().chain(&written_tail[common..]).any(|&bit| bit),
        "{context}: all bits after the model extents, except final byte alignment");
}
