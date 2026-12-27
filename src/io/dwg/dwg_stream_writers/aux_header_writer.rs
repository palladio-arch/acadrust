//! DWG Auxiliary Header section writer
//!
//! Writes the AuxHeader section containing DWG-internal version info,
//! save counts, timestamps, and HANDSEED.
//!
//! Based on the reference `DwgAuxHeaderWriter`.

use super::header_writer::split_days;
use crate::document::{CadDocument, DwgAuxHeaderRepeats, DwgAuxHeaderValues, HeaderVariables};
use crate::io::dwg::dwg_reader::aux_header_release_extra;
use crate::io::dwg::dwg_stream_writers::DwgBitWriter;
use crate::io::dwg::dwg_version::DwgVersion;
use crate::types::DxfVersion;

/// Map DxfVersion to the internal DWG version number used in AuxHeader.
///
/// These are the values from `ACadVersion` in C#:
/// AC1012=19, AC1014=21, AC1015=23, AC1018=25, AC1021=27,
/// AC1024=29, AC1027=31, AC1032=33
pub(crate) fn dwg_internal_version(version: DxfVersion) -> i16 {
    match version {
        DxfVersion::AC1012 => 19,
        DxfVersion::AC1014 => 21,
        DxfVersion::AC1015 => 23,
        DxfVersion::AC1018 => 25,
        DxfVersion::AC1021 => 27,
        DxfVersion::AC1024 => 29,
        DxfVersion::AC1027 => 31,
        DxfVersion::AC1032 => 33,
        _ => 23, // default to R2000
    }
}

/// Map DxfVersion to the maintenance release version this library writes of
/// its own: at 0x12 of every file from AC1018 on, and at 0x0B and in AuxHeader
/// where `written_maintenance_version` keeps no other.
pub fn dwg_maintenance_version(version: DxfVersion) -> i16 {
    match version {
        DxfVersion::AC1021 => 25, // 0x19
        DxfVersion::AC1024 => 30, // 0x1E
        DxfVersion::AC1027 => 29, // 0x1D
        // The application writes 0 in the file header's two maintenance bytes
        // (0x0B, 0x12) and the AuxHeader fields of its AC1032 files; a
        // non-zero byte there makes the application report the drawing as
        // written by a newer release. The AC1032 section layout does not
        // depend on the byte (its extra section RL is unconditional), so
        // the application's own value is the safe one.
        DxfVersion::AC1032 => 0,
        _ => 0,
    }
}

/// The maintenance release version a file from AC1018 on states at 0x0B, by
/// which its sections are laid out and which an AuxHeader made anew repeats.
///
/// It is the document's own where `version` is the exact format the document
/// was read from, zero included. In AC1024 and AC1027 a value of 3 or less
/// means another layout of Header and Classes, which the writer does not
/// choose: it writes its own number there.
pub(crate) fn written_maintenance_version(document: &CadDocument, version: DxfVersion) -> u8 {
    let read = document.maintenance_version;
    let other_layout = matches!(version, DxfVersion::AC1024 | DxfVersion::AC1027) && read <= 3;
    if document.dwg_source_version == Some(version) && !other_layout {
        read
    } else {
        dwg_maintenance_version(version) as u8
    }
}

/// Write the AuxHeader section.
///
/// # Arguments
/// * `version` - Target DXF version
/// * `header` - Document header variables (for timestamps and HANDSEED)
///
/// # Returns
/// Raw section bytes.
pub fn write_aux_header(version: DxfVersion, header: &HeaderVariables) -> Vec<u8> {
    write_aux_header_with_release(
        version,
        header,
        dwg_maintenance_version(version),
        &DwgAuxHeaderValues::default(),
    )
}

/// The values the AuxHeader section repeats, as the DWG writer stores them for
/// `header`.
pub(crate) fn repeated_header_values(header: &HeaderVariables) -> DwgAuxHeaderRepeats {
    DwgAuxHeaderRepeats {
        created: split_days(header.universal_create_or_local()),
        updated: split_days(header.universal_update_or_local()),
        handle_seed: header.handle_seed,
    }
}

/// The AuxHeader section of a document whose DWG header is written as
/// `header`.
///
/// In the format the document was read in this is the section as read. Of the
/// two dates and the next free handle, each is written into it only where
/// `header` says another than the header of the file read.
pub(crate) fn write_document_aux_header(
    document: &CadDocument,
    version: DxfVersion,
    header: &HeaderVariables,
    maintenance_ver: i16,
) -> Vec<u8> {
    let own =
        || write_aux_header_with_release(version, header, maintenance_ver, &document.dwg_aux_header);
    let Some(source) = document.dwg_source_aux_header.as_ref().filter(|s| s.version == version)
    else {
        return own();
    };

    let mut section = source.bytes.clone();
    let read = &source.header;
    let written = repeated_header_values(header);
    let created = 63 + 3 * aux_header_release_extra(version);
    let values = [
        (written.created != read.created, created, 8),
        (written.updated != read.updated, created + 8, 8),
        (written.handle_seed != read.handle_seed, created + 16, 4),
    ];
    if values.iter().any(|&(changed, ..)| changed) {
        let own = own();
        for (_, at, len) in values.into_iter().filter(|&(changed, ..)| changed) {
            section[at..at + len].copy_from_slice(&own[at..at + len]);
        }
    }
    section
}

pub(crate) fn write_aux_header_with_release(
    version: DxfVersion,
    header: &HeaderVariables,
    maintenance_ver: i16,
    values: &DwgAuxHeaderValues,
) -> Vec<u8> {
    let dwg_version = DwgVersion::from_dxf_version(version).unwrap_or(DwgVersion::AC15);
    let mut writer = DwgBitWriter::new(dwg_version, version);

    let internal_ver = dwg_internal_version(version);

    // R2018+ widens every maintenance field to RL. Writing RS there shifts the
    // educational plot stamp onto the save counter, which flags the file as
    // student-made.
    let write_maint = |writer: &mut DwgBitWriter| {
        if version >= DxfVersion::AC1032 {
            writer.write_raw_long(maintenance_ver as i32);
        } else {
            writer.write_raw_short(maintenance_ver);
        }
    };

    // RC: 0xFF, 0x77, 0x01
    writer.write_byte(0xFF);
    writer.write_byte(0x77);
    writer.write_byte(0x01);

    // RS: DWG version
    writer.write_raw_short(internal_ver);

    // RS (RL in R2018+): Maintenance release version
    write_maint(&mut writer);

    // RL: First stored save count
    writer.write_raw_long(values.first_save_count);
    // RL: -1
    writer.write_raw_long(-1);

    // RS: Save count parts, stored independently
    writer.write_raw_short(values.save_count_part1);
    writer.write_raw_short(values.save_count_part2);

    // RL: 0
    writer.write_raw_long(0);

    // RS: DWG version string (repeated)
    writer.write_raw_short(internal_ver);
    // RS: Maintenance version
    write_maint(&mut writer);
    // RS: DWG version string (repeated again)
    writer.write_raw_short(internal_ver);
    // RS: Maintenance version (repeated)
    write_maint(&mut writer);

    // RS: 0x0005
    writer.write_raw_short(0x0005);
    // RS: 0x0893
    writer.write_raw_short(0x0893);
    // RS: 0x0005
    writer.write_raw_short(0x0005);
    // RS: 0x0893
    writer.write_raw_short(0x0893);
    // RS: 0x0000
    writer.write_raw_short(0);
    // RS: 0x0001
    writer.write_raw_short(1);

    // RL: 0x0000 (×5)
    for _ in 0..5 {
        writer.write_raw_long(0);
    }

    // TD: TDCREATE (Julian date as 8 bytes: day + milliseconds)
    let (create_day, create_ms) = split_days(header.universal_create_or_local());
    writer.write_8bit_julian_date(create_day, create_ms);

    // TD: TDUPDATE (Julian date as 8 bytes)
    let (update_day, update_ms) = split_days(header.universal_update_or_local());
    writer.write_8bit_julian_date(update_day, update_ms);

    // RL: HANDSEED (if < 0x7FFFFFFF, else -1)
    let handseed = if header.handle_seed <= 0x7FFFFFFF {
        header.handle_seed as i32
    } else {
        -1
    };
    writer.write_raw_long(handseed);

    // RL: Educational plot stamp
    writer.write_raw_long(values.educational_mark);

    // RS: 0
    writer.write_raw_short(0);
    // RS: Later stored save value
    writer.write_raw_short(values.later_save_count);

    // RL: 0 (×3)
    writer.write_raw_long(0);
    writer.write_raw_long(0);
    writer.write_raw_long(0);

    // RL: Last stored save count
    writer.write_raw_long(values.last_save_count);

    // RL: 0 (×4)
    writer.write_raw_long(0);
    writer.write_raw_long(0);
    writer.write_raw_long(0);
    writer.write_raw_long(0);

    writer.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::split_days as julian_from_f64;
    use super::*;

    #[test]
    fn test_dwg_internal_version() {
        assert_eq!(dwg_internal_version(DxfVersion::AC1012), 19);
        assert_eq!(dwg_internal_version(DxfVersion::AC1015), 23);
        assert_eq!(dwg_internal_version(DxfVersion::AC1018), 25);
        assert_eq!(dwg_internal_version(DxfVersion::AC1032), 33);
    }

    #[test]
    fn test_julian_from_f64() {
        let (day, ms) = julian_from_f64(2451544.5);
        assert_eq!(day, 2451544);
        assert!(ms > 0);
    }

    #[test]
    fn test_write_aux_header_starts_with_magic() {
        let header = HeaderVariables::default();
        let data = write_aux_header(DxfVersion::AC1015, &header);

        // Should start with 0xFF, 0x77, 0x01
        assert_eq!(data[0], 0xFF);
        assert_eq!(data[1], 0x77);
        assert_eq!(data[2], 0x01);
    }

    #[test]
    fn test_write_aux_header_contains_version() {
        let header = HeaderVariables::default();
        let data = write_aux_header(DxfVersion::AC1015, &header);

        // Version 23 (AC1015) as LE i16 at offset 3
        assert_eq!(data[3], 23);
        assert_eq!(data[4], 0);
    }

    #[test]
    fn test_write_aux_header_r2018_longer() {
        let header = HeaderVariables::default();
        let data_2000 = write_aux_header(DxfVersion::AC1015, &header);
        let data_2018 = write_aux_header(DxfVersion::AC1032, &header);

        // R2018 widens the three maintenance fields to RL. The maintenance
        // value is the reference application's own (0 for AC1032 — see
        // [`dwg_maintenance_version`]).
        assert_eq!(data_2018.len(), data_2000.len() + 6);
        assert_eq!(&data_2018[5..9], &[0, 0, 0, 0]);
        // The educational plot stamp sits right after HANDSEED and must be 0.
        assert_eq!(&data_2018[89..93], &[0, 0, 0, 0]);
    }
}
