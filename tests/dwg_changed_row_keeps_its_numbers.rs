//! A polyline, a mesh or one of a mesh's corners and faces keeps the numbers
//! that its record states beside its values when something else of the row is
//! changed.
//!
//! A document holds every common value of these records in fields, but for
//! three numbers: the one beside a true colour, with the byte that says the
//! colour's kind; the full number of an invisibility, of which a field has the
//! lowest bit; and the number of a line weight, where 28 and 29 say the same.
//! A record made anew states the library's own numbers for them. Each belongs
//! to a value, and is the file's only while that value is.
//!
//! The numbers are read from the bits of the records, in each format from
//! AC1018 on and in both ways of reading. Nothing is asserted here of the
//! corners of a 2D or a 3D polyline or of an end marker.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/old_sequences.rs"]
mod old_sequences;

use acadrust::entities::SurfaceSmoothType;
use acadrust::{CadDocument, DxfVersion, EntityType};
use dwg_records::{assert_none, Records, FORMATS, READINGS};
use old_sequences::record_bits::{Record, StoredColor, CHANGES};
use old_sequences::*;

const POLYLINES: [u64; 2] = [POLYLINE, POLYLINE_3D];
const MESHES: [u64; 2] = [MESH, FACES];

/// Each of these rows changed by `act`, by the ordinary call: every one of its
/// records with fields for its values keeps its numbers.
fn check(source: impl Fn(DxfVersion) -> Vec<u8>, owners: &[u64], what: &str, act: fn(&mut EntityType)) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for owner in owners {
                let row = sequence(*owner);
                let what = format!("{version:?} {reading:?} {}, {what}", row.what);
                let saved = Saved::after(&file, &before, reading, |doc| edit(doc, *owner, act));
                wrong.extend(saved.wrong_numbers(&what, &unfolded(row)));
            }
        }
    }
    assert_none(&wrong);
}

/// Beside the colour stands 17, the invisibility is 2, and the line weight's
/// number 28. Today a moved corner makes them 0, 0 and, in the ordinary way of
/// reading, 29.
#[test]
fn a_polyline_with_a_moved_corner_keeps_the_number_beside_its_colour() {
    check(source, &POLYLINES, "a corner moved", move_a_part);
}

/// The byte is 0 here, or that of an index in the place of a colour. Today it
/// becomes `C2`, and the index is written without these 32 bits.
#[test]
fn a_changed_polyline_keeps_the_byte_that_says_its_colours_kind() {
    for kind in [0x00, 0xc3] {
        let what = format!("a colour of the kind {kind:02X}");
        check(|version| source_of_kind(version, kind), &POLYLINES, &what, move_a_part);
    }
}

/// The corners and faces state 2, 10 and 4 for an invisibility, the number 251
/// beside a colour, and 28 and 25 for a line weight. Today the invisibilities
/// become 0, the number beside the colour 0, 28 in the ordinary way of reading
/// 29, and 25 becomes 31.
#[test]
fn a_mesh_with_a_moved_corner_keeps_the_numbers_of_its_corners_and_faces() {
    check(source, &MESHES, "a corner moved", move_a_part);
}

/// The same where a face or the mesh itself is changed and no corner.
#[test]
fn a_mesh_changed_elsewhere_keeps_the_numbers_of_its_corners_and_faces() {
    check(source, &MESHES, "a face or the smoothing changed", |entity| match entity {
        EntityType::PolygonMesh(mesh) => mesh.smooth_type = SurfaceSmoothType::Cubic,
        EntityType::PolyfaceMesh(faces) => faces.faces[1].index1 = -1,
        other => panic!("{other:?} is no mesh"),
    });
}

/// Today it becomes `C2`, and the index is written without these 32 bits.
#[test]
fn a_changed_mesh_keeps_the_byte_that_says_a_corners_kind_of_colour() {
    for kind in [0x00, 0xc3] {
        let what = format!("a colour of the kind {kind:02X}");
        check(|version| source_of_kind(version, kind), &MESHES, &what, move_a_part);
    }
}

/// The caller's colour, visibility and line weight win over what the file
/// said, on the owner and on each corner and face. This passes where no number
/// is taken from the stored bytes, and fails where one is taken without a look
/// at the value it belongs to.
#[test]
fn a_changed_value_of_a_row_takes_no_number_of_the_files() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for owner in POLYLINES.into_iter().chain(MESHES) {
                for record in unfolded(sequence(owner)) {
                    for change in &CHANGES {
                        let saved = Saved::after(&file, &before, reading, |doc| {
                            edit(doc, owner, |entity| (change.act)(common_of(entity, record)));
                        });
                        let common = Record::of(&saved.written, record).common;
                        if !(change.is_stated)(&common) {
                            wrong.push(format!(
                                "{version:?} {reading:?}, {record:X} given {}: it states {:X?}, {} and {}",
                                change.what, common.color, common.invisibility, common.line_weight
                            ));
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A caller shows what the file hides with a number above 1: the record then
/// states 0, and none of the bits above the lowest.
#[test]
fn a_shown_part_of_a_row_states_no_bits_of_the_old_invisibility() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source_with(version, |_, _, common| common.invisibility = 5);
        let before = Records::of(&file);
        for reading in READINGS {
            for owner in POLYLINES.into_iter().chain(MESHES) {
                for record in unfolded(sequence(owner)) {
                    let saved = Saved::after(&file, &before, reading, |doc| {
                        edit(doc, owner, |entity| common_of(entity, record).invisible = false);
                    });
                    let states = Record::of(&saved.written, record).common.invisibility;
                    if states != 0 {
                        wrong.push(format!("{version:?} {reading:?}: {record:X} states {states}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// A new row under the numbers of an old one, with the same colours, shown and
/// with the layer's line weight as the old one: only a number can be other.
/// This passes where no number is taken from the stored bytes, and fails where
/// an old row is not forgotten.
#[test]
fn a_new_row_under_old_numbers_gets_none_of_its_numbers() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            for owner in POLYLINES.into_iter().chain(MESHES) {
                for (way, replace) in REPLACEMENTS {
                    for with_copy in [false, true] {
                        let saved = Saved::after(&file, &before, reading, |doc| {
                            let copy = with_copy.then(|| doc.clone());
                            replace(doc, new_row(version, owner));
                            drop(copy);
                        });
                        for record in unfolded(sequence(owner)) {
                            let common = Record::of(&saved.written, record).common;
                            let states = (common.color, common.invisibility, common.line_weight);
                            if states != (StoredColor::long(0xc211_2233, 158), 0, 29) {
                                wrong.push(format!(
                                    "{version:?} {reading:?} {way}, a copy {with_copy}: {record:X} states {states:X?}"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The corners and faces of a changed mesh name nothing that was taken out or
/// has another number now, and a plot style that a repair renumbered by its new
/// number. What they name stands in fields, so this holds of the fields too.
/// Today they name the old number of a line type that was
/// taken out and of a plot style that a repair renumbered, and in the ordinary
/// way of reading a new object under the number of a missing reactor.
#[test]
fn a_changed_meshs_parts_name_nothing_that_is_gone() {
    type Removal = (&'static str, u64, fn(&mut CadDocument));
    let gone: [Removal; 3] = [
        ("line type", PART_LINE_TYPE, |doc| {
            doc.line_types.remove(PART_LINE_TYPE_NAME).expect("line type");
        }),
        ("plot style", PLOT_STYLE, |doc| renumber_object(doc, PLOT_STYLE)),
        ("reactor", NOBODY, |doc| put_object(doc, "NEW", NOBODY)),
    ];
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let plot_style = renumbered(&mut read_either(&file, reading, false), PLOT_STYLE);
            for (place, number, take) in gone {
                let saved = Saved::after(&file, &before, reading, |doc| {
                    take(doc);
                    MESHES.into_iter().for_each(|owner| edit(doc, owner, move_a_part));
                });
                for record in MESHES.into_iter().flat_map(|owner| unfolded(sequence(owner))) {
                    let common = Record::of(&saved.written, record).common;
                    if common.names(place, number) {
                        wrong.push(format!("{version:?} {reading:?}: {record:X} still names {number:X} as its {place}"));
                    }
                    let is_moved = place == "plot style" && Record::of(&before, record).common.names(place, number);
                    if is_moved && !common.names(place, plot_style) {
                        wrong.push(format!("{version:?} {reading:?}: {record:X} does not name the {place} {plot_style:X}"));
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The layer of the corners and faces is taken out: they are on the one that
/// every drawing has, as any other entity then is. This passes today, and
/// fails where the number of the layer is taken from the stored bytes.
#[test]
fn a_changed_meshs_parts_whose_layer_is_gone_are_on_layer_0() {
    for version in FORMATS {
        let file = source(version);
        let before = Records::of(&file);
        for reading in READINGS {
            let doc = read_either(&file, reading, false);
            let zero = doc.layers.get("0").expect("layer 0").handle.value();
            let saved = Saved::after(&file, &before, reading, |doc| {
                doc.layers.remove(PART_LAYER_NAME).expect("layer");
                MESHES.into_iter().for_each(|owner| edit(doc, owner, move_a_part));
            });
            for record in MESHES.into_iter().flat_map(|owner| sequence(owner).parts) {
                assert_eq!(Record::of(&before, *record).common.layer, PART_LAYER, "{version:?}: the source");
                let layer = Record::of(&saved.written, *record).common.layer;
                assert_eq!(layer, zero, "{version:?} {reading:?}: the layer of {record:X}");
            }
        }
    }
}
