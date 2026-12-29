//! What an AC1009 record states and the intermediate DXF leaves out: the
//! oblique angle of a linear dimension, and the second point of an attribute
//! that is not justified by it. A save in that format puts both into the
//! records of a drawing that was read in it.

use std::collections::HashMap;
use std::sync::Arc;

use super::entities::EntityRecord;
use super::DxfRecords;
use crate::entities::{Dimension, EntityType};
use crate::error::{DxfError, Result};
use crate::types::{is_same_real, DxfVersion, Handle, Vector3};
use crate::CadDocument;

const OBLIQUE_ANGLE: i32 = 52;
const SECOND_POINT: i32 = 11;

fn handle(record: &EntityRecord) -> Option<Handle> {
    let value = u64::from_str_radix(record.string(5).trim(), 16).ok()?;
    (value != 0).then_some(Handle::new(value))
}

fn is_attribute(record: &EntityRecord) -> bool {
    matches!(record.kind.as_str(), "ATTRIB" | "ATTDEF")
}

/// Note the attributes and definitions that have a second point although their
/// justification does not use it.
pub(super) fn note_second_points(document: &mut CadDocument, records: [&[EntityRecord]; 2]) {
    let noted: Vec<Handle> = records
        .into_iter()
        .flatten()
        .filter(|record| {
            is_attribute(record)
                && record.has(SECOND_POINT)
                && record.integer(72, 0) == 0
                && record.integer(74, 0) == 0
        })
        .filter_map(handle)
        .collect();
    if !noted.is_empty() {
        Arc::make_mut(&mut document.as_read).r12_second_points.extend(noted);
    }
}

/// The handles that REPEAT records state in the file, asked before the import
/// gives the others one.
pub(super) fn stated_repeats(records: [&[EntityRecord]; 2]) -> Vec<Handle> {
    let repeats = records.into_iter().flatten().filter(|record| record.kind == "REPEAT");
    repeats.filter_map(handle).collect()
}

pub(super) fn note_stated_repeats(document: &mut CadDocument, stated: Vec<Handle>) {
    if !stated.is_empty() {
        Arc::make_mut(&mut document.as_read).r12_stated_repeats.extend(stated);
    }
}

/// Take the handle off each REPEAT that did not state it in the file.
pub(super) fn drop_repeat_handles<'r>(document: &CadDocument, records: impl Iterator<Item = &'r mut EntityRecord>) {
    let stated = &document.as_read.r12_stated_repeats;
    for record in records.filter(|record| record.kind == "REPEAT") {
        if !handle(record).is_some_and(|handle| stated.contains(&handle)) {
            record.pairs.retain(|(code, _)| *code != 5);
        }
    }
}

/// An attribute of the document or a definition of one.
struct Attribute {
    handle: Handle,
    kind: &'static str,
    /// Its insertion point and its height, by which a record is told where the
    /// records have no handles.
    place: [f64; 4],
    /// The second point it was read with, where its justification still does
    /// not use it.
    second: Option<Vector3>,
}

fn attributes(document: &CadDocument) -> Vec<Attribute> {
    let place = |point: Vector3, height: f64| [point.x, point.y, point.z, height];
    let second = |handle: Handle, justification: [i16; 2], point: Vector3| {
        let is_noted = justification == [0, 0] && document.as_read.r12_second_points.contains(&handle);
        is_noted.then_some(point)
    };
    let of_value = |attribute: &crate::entities::AttributeEntity| {
        let handle = attribute.common.handle;
        let justification = [
            attribute.horizontal_alignment.to_value(),
            attribute.vertical_alignment.to_value(),
        ];
        Attribute {
            handle,
            kind: "ATTRIB",
            place: place(attribute.insertion_point, attribute.height),
            second: second(handle, justification, attribute.alignment_point),
        }
    };
    let mut found = Vec::new();
    for entity in document.entities() {
        match entity {
            EntityType::Insert(insert) => found.extend(insert.attributes.iter().map(of_value)),
            EntityType::AttributeEntity(attribute) => found.push(of_value(attribute)),
            EntityType::AttributeDefinition(definition) => {
                let handle = definition.common.handle;
                let justification = [
                    definition.horizontal_alignment.to_value(),
                    definition.vertical_alignment.to_value(),
                ];
                found.push(Attribute {
                    handle,
                    kind: "ATTDEF",
                    place: place(definition.insertion_point, definition.height),
                    second: second(handle, justification, definition.alignment_point),
                });
            }
            _ => {}
        }
    }
    found
}

fn put_second_point(record: &mut EntityRecord, point: Vector3) {
    if !record.has(SECOND_POINT) {
        for (offset, value) in [(0, point.x), (10, point.y), (20, point.z)] {
            record.pairs.push((SECOND_POINT + offset, value.to_string()));
        }
    }
}

/// Whether both places are the same but for what the text of a number leaves
/// out of it, also where one is no number.
fn is_same_place(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| {
        is_same_real(*a, *b) || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(1.0)
    })
}

/// Put what was read back into the records of `document`.
///
/// # Errors
/// The records of a drawing that is brought down to AC1009 have no handles.
/// An attribute whose record cannot be told there by its place would lose its
/// second point: the save is refused with its handle.
pub(super) fn restore(document: &CadDocument, records: &mut DxfRecords) -> Result<()> {
    if document.dwg_source_version != Some(DxfVersion::AC1009) {
        return Ok(());
    }
    let all = || records.entities.iter().chain(&records.blocks);
    let is_handleless = all().any(|record| is_attribute(record) && handle(record).is_none());
    let attributes = if document.as_read.r12_second_points.is_empty() {
        Vec::new()
    } else {
        attributes(document)
    };
    let mut by_handle: HashMap<Handle, Vector3> = HashMap::new();
    let mut by_place: Vec<(&Attribute, Vector3)> = Vec::new();
    for attribute in &attributes {
        let Some(point) = attribute.second else {
            continue;
        };
        if !is_handleless {
            by_handle.insert(attribute.handle, point);
            continue;
        }
        // Every attribute at the place has to have the same second point, and
        // a record.
        let at_place = |other: &&Attribute| {
            other.kind == attribute.kind && is_same_place(&other.place, &attribute.place)
        };
        let of_place = |record: &&EntityRecord| {
            record.kind == attribute.kind && is_same_place(&record_place(record), &attribute.place)
        };
        let has_point = |other: &Attribute| other.second.is_some_and(|second| second.is_same(point));
        let is_told = attributes.iter().filter(at_place).all(has_point)
            && attributes.iter().filter(at_place).count() == all().filter(of_place).count();
        if !is_told {
            return Err(DxfError::Encoding(format!(
                "{} {} has a second point that its justification does not use; brought down to AC1009 beside an entity of a newer format, the drawing would lose it",
                attribute.kind, attribute.handle
            )));
        }
        by_place.push((attribute, point));
    }
    for record in records.entities.iter_mut().chain(&mut records.blocks) {
        if record.kind == "DIMENSION" && !record.has(OBLIQUE_ANGLE) {
            let entity = handle(record).and_then(|handle| document.get_entity(handle));
            if let Some(EntityType::Dimension(dimension)) = entity {
                if let Dimension::Linear(linear) = &**dimension {
                    if linear.ext_line_rotation != 0.0 {
                        let angle = linear.ext_line_rotation.to_degrees();
                        record.pairs.push((OBLIQUE_ANGLE, angle.to_string()));
                    }
                }
            }
        } else if is_attribute(record) {
            let point = match handle(record) {
                Some(handle) => by_handle.get(&handle).copied(),
                None if by_place.is_empty() => None,
                None => {
                    let place = record_place(record);
                    let mut told = by_place.iter().filter(|(attribute, _)| {
                        attribute.kind == record.kind && is_same_place(&place, &attribute.place)
                    });
                    told.next().map(|(_, point)| *point)
                }
            };
            if let Some(point) = point {
                put_second_point(record, point);
            }
        }
    }
    Ok(())
}

fn record_place(record: &EntityRecord) -> [f64; 4] {
    [10, 20, 30, 40].map(|code| record.number(code, 0.0))
}
