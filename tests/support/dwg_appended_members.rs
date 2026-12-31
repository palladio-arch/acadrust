use acadrust::io::dwg::dwg_reference_type::DwgReferenceType::{self, HardOwnership, HardPointer, SoftPointer};
use acadrust::io::dwg::dwg_stream_readers::merged_reader::DwgMergedReader;
use acadrust::io::dwg::dwg_stream_readers::object_reader::{common::*, DwgObjectReader};
use acadrust::{DxfVersion, Handle};

// The common record prefix is followed by a count in the data stream and
// members in the handle stream. Excise only the count and newly appended
// handles; compare the remaining payload, including old reference encodings,
// any unknown data, text, and handles on either side of the list.
pub fn appended(
    kind: i16,
    version: DxfVersion,
    original: DwgMergedReader,
    written: DwgMergedReader,
    decoder: &DwgObjectReader,
    additions: &[Handle],
) {
    let old = membership(kind, version, original, decoder, 0);
    let new = membership(kind, version, written, decoder, additions.len());
    let (kept, appended) = new.members.split_at(old.members.len());
    assert!(kept == old.members.as_slice() && appended.iter().map(|&(target, _)| target).eq(additions.iter().map(|h| h.value())),
        "old members must remain ordered and new members appended: kept {kept:?}, appended {appended:?}; expected {:?} then {additions:?}", old.members);
    let expected = old.members.iter().find_map(|&(target, reference)| (target != 0).then_some(reference))
        .unwrap_or(match kind {
            OBJ_BLOCK_HEADER => HardOwnership,
            OBJ_BLOCK_CONTROL | OBJ_LAYER_CONTROL | OBJ_APPID_CONTROL => DwgReferenceType::SoftOwnership,
            _ => panic!("not an appended membership list: {kind}"),
        });
    for &(target, reference) in appended {
        assert_eq!(reference, expected, "ownership reference of added member {target:X} in record kind {kind}");
    }
    assert!(new.other == old.other, "bytes outside changed list differ in record kind {kind}");
}

fn block_list_start(version: DxfVersion, raw: &mut DwgMergedReader) -> String {
    let name = raw.read_variable_text();
    if version < DxfVersion::AC1021 {
        raw.read_bit();
        raw.read_bit_short();
        raw.read_bit();
    } else {
        raw.read_bit_short();
    }
    raw.read_bit(); // Anonymous.
    raw.read_bit(); // Has attributes.
    assert!(!raw.read_bit(), "owned block is not an xref");
    assert!(!raw.read_bit(), "owned block is not an xref overlay");
    raw.read_bit(); // Loaded.
    name
}

fn insert_count(raw: &mut DwgMergedReader) -> usize {
    raw.read_3bit_double();
    raw.read_variable_text();
    let mut count = 0;
    while raw.read_byte() != 0 {
        raw.check_error().expect("unterminated block insertion count");
        count += 1;
    }
    count
}

pub fn block_references(
    raw: &mut DwgMergedReader, version: DxfVersion, start: Handle, members: &[Handle], end: Handle,
    inserts: &[Handle], what: &str,
) -> String {
    let name = block_list_start(version, raw);
    assert_eq!(raw.read_bit_long() as usize, members.len(), "{what}: new block member count");
    assert_eq!(raw.read_typed_handle(), (0, HardPointer), "{what}: new block's null xref pointer");
    assert_eq!(raw.read_typed_handle(), (start.value(), HardOwnership), "{what}: new block's BLOCK ownership");
    for member in members {
        assert_eq!(raw.read_typed_handle(), (member.value(), HardOwnership),
            "{what}: new block member {member} ownership");
    }
    assert_eq!(raw.read_typed_handle(), (end.value(), HardOwnership), "{what}: new block's ENDBLK ownership");
    assert_eq!(insert_count(raw), inserts.len(), "{what}: new block's reverse INSERT count");
    for insert in inserts {
        assert_eq!(raw.read_typed_handle(), (insert.value(), SoftPointer),
            "{what}: new block's reverse INSERT pointer for {insert}");
    }
    assert_eq!(raw.read_typed_handle(), (0, HardPointer), "{what}: new block has no layout");
    raw.check_error().expect("complete new block references");
    name
}

pub enum EntityOwner {
    Block(u64),
    Model(u64),
}

// The library's entity reader resolves handles but discards the reference
// kind. New scene records have no preview, reactors, extension dictionary or
// color-book pointer, so the typed layer pointer follows the optional owner.
pub fn entity_references(
    raw: &mut DwgMergedReader, kind: i16, decoder: &DwgObjectReader, version: DxfVersion,
    owner: EntityOwner, layer: u64, what: &str,
) {
    let (owner, model) = match owner {
        EntityOwner::Block(handle) => (handle, false),
        EntityOwner::Model(handle) => (handle, true),
    };
    let record = decoder.read_common_data(raw, kind).handle;
    assert!(!raw.read_bit(), "{what}: new entity {record:X} has no graphic preview");
    let mode = raw.main_mut().read_2bits();
    if mode == 0 {
        assert_eq!(raw.read_typed_handle(), (owner, SoftPointer), "{what}: owner pointer of new entity {record:X}");
    } else {
        assert!(mode == 2 && model, "{what}: new entity {record:X} must belong to its block");
    }
    assert_eq!(raw.read_bit_long(), 0, "{what}: new entity {record:X} has no reactors");
    assert!(raw.read_bit(), "{what}: new entity {record:X} has no extension dictionary");
    if version >= DxfVersion::AC1027 {
        raw.read_bit(); // Data store flag.
    }
    assert!(!raw.read_en_color().2, "{what}: new entity {record:X} has no color-book pointer");
    assert_eq!(raw.read_typed_handle(), (layer, HardPointer), "{what}: layer pointer of new entity {record:X}");
    raw.check_error().expect("complete new entity references");
}

pub fn application_reference(raw: &mut DwgMergedReader, version: DxfVersion, app: u64, what: &str) {
    // EED references are inline in the main stream, after the record's own
    // handle (and AC1018's deferred size word), not in the handle stream.
    if version == DxfVersion::AC1018 { raw.read_raw_long(); }
    raw.main_mut().read_handle();
    let mut seen = 0;
    loop {
        let count = raw.read_bit_short();
        assert!(count >= 0, "{what}: invalid EED block length");
        if count == 0 { break; }
        let mut kind = DwgReferenceType::Undefined;
        if raw.main_mut().read_handle_reference(0, &mut kind) == app {
            assert_eq!(kind, HardPointer, "{what}: application pointer");
            seen += 1;
        }
        for _ in 0..count { raw.read_byte(); }
    }
    assert_eq!(seen, 1, "{what}: exactly one reference to the added application");
    raw.check_error().expect("complete new application reference");
}

struct Membership {
    members: Vec<(u64, DwgReferenceType)>,
    other: Vec<bool>,
}

fn membership(
    kind: i16,
    version: DxfVersion,
    mut raw: DwgMergedReader,
    decoder: &DwgObjectReader,
    added: usize,
) -> Membership {
    let body_start = raw.position_in_bits() as usize + if version == DxfVersion::AC1018 { 32 } else { 0 };
    let body = raw.raw_merged_data();
    decoder.read_common_non_entity_data(&mut raw, kind);
    let block = kind == OBJ_BLOCK_HEADER;
    if block {
        block_list_start(version, &mut raw);
    }
    let count_start = raw.position_in_bits() as usize;
    let count = usize::try_from(raw.read_bit_long()).unwrap();
    assert!(count <= body.len(), "more members than bytes in membership record");
    let count_end = raw.position_in_bits() as usize;
    if block {
        raw.read_handle(); // Null.
        raw.read_handle(); // BLOCK.
    }
    let mut members = Vec::with_capacity(count);
    for _ in 0..count.checked_sub(added).expect("membership count includes additions") {
        members.push(raw.read_typed_handle());
    }
    let added_start = body.len() * 8 - raw.handle_remaining_bits() as usize;
    for _ in 0..added {
        members.push(raw.read_typed_handle());
    }
    let added_end = body.len() * 8 - raw.handle_remaining_bits() as usize;
    if kind == OBJ_BLOCK_CONTROL {
        raw.read_handle(); // Model space.
        raw.read_handle(); // Paper space.
    } else if block {
        raw.read_handle(); // ENDBLK.
        // Find the reverse INSERT count, stored in the data stream after the
        // base point and path, then skip the corresponding handles and LAYOUT.
        for _ in 0..insert_count(&mut raw) {
            raw.read_handle();
        }
        raw.read_handle(); // LAYOUT.
    }
    raw.check_error().expect("invalid membership record");
    // Final byte alignment is not a value. Preserve any complete trailing
    // bytes that the split reader did not recognize.
    let final_bit = body.len() * 8 - raw.handle_remaining_bits() as usize % 8;
    let other = (body_start..count_start).chain(count_end..added_start).chain(added_end..final_bit)
        .map(|bit| body[bit / 8] & (0x80 >> (bit % 8)) != 0).collect();
    Membership { members, other }
}
