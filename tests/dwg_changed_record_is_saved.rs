//! What a caller changes on a drawn record is in the saved drawing, by
//! whatever way the caller changed it.
//!
//! An entity read from a DWG keeps the bytes of its record, and from AC1018 on
//! a save in the same format copies them. `get_entity_mut` and `entities_mut`
//! take these bytes away, since the entity may be changed behind them, and a
//! `clone` does not carry them. An entity that a caller takes out of the
//! document whole does carry them, and so does the one that a reading hands to
//! its visitor: when it is changed and given back, the old bytes stand beside
//! the new values, and a save that copies them undoes the change without a
//! word.
//!
//! Each test holds the written file by the values and the references that its
//! records state, in each format from AC1018 on and in both ways of reading.
//! The tests whose name begins with `control` pass also where a save trusts
//! the bytes without comparing; the others fail there.

#[path = "support/dwg_records.rs"]
mod dwg_records;

use acadrust::entities::{Circle, Insert, Line, LwPolyline, Text};
use acadrust::objects::{Dictionary, Material, ObjectType};
use acadrust::tables::{BlockRecord, Layer, LineType, TextStyle};
use acadrust::types::{Color, LineWeight, Vector2, Vector3};
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use dwg_records::{assert_none, read, read_visiting, with_records, write, Reading, Records, FORMATS, READINGS};
use std::sync::Arc;

const MODEL: &str = "*Model_Space";

/// A drawing with one entity of each kind that goes back by its bytes, all on
/// the layer "Own", with the line type "Own line" and with a dictionary, a
/// reactor and, where the format has one, a material of their own.
struct Source {
    file: Vec<u8>,
    drawn: Vec<(&'static str, Handle)>,
}

fn layer(doc: &mut CadDocument, name: &str) -> Handle {
    let mut layer = Layer::new(name);
    layer.handle = doc.allocate_handle();
    let handle = layer.handle;
    doc.layers.add(layer).unwrap();
    handle
}

fn line_type(doc: &mut CadDocument, name: &str) -> Handle {
    let mut line_type = LineType::new(name);
    line_type.handle = doc.allocate_handle();
    let handle = line_type.handle;
    doc.line_types.add(line_type).unwrap();
    handle
}

fn text_style(doc: &mut CadDocument, name: &str) -> Handle {
    let mut style = TextStyle::new(name);
    style.handle = doc.allocate_handle();
    let handle = style.handle;
    doc.text_styles.add(style).unwrap();
    handle
}

fn block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut block = BlockRecord::new(name);
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    let handle = block.handle;
    doc.block_records.add(block).unwrap();
    handle
}

fn source(version: DxfVersion) -> Source {
    let mut doc = CadDocument::with_version(version);
    for name in ["Own", "Other"] {
        layer(&mut doc, name);
    }
    line_type(&mut doc, "Own line");
    text_style(&mut doc, "Own style");
    for name in ["Own block", "Other block"] {
        block(&mut doc, name);
    }
    let mut material = Material::new();
    material.name = "Own material".into();
    material.handle = doc.allocate_handle();
    material.owner = doc.header.acad_material_dict_handle;
    let material_handle = material.handle;
    if let Some(ObjectType::Dictionary(materials)) = doc.objects.get_mut(&material.owner) {
        materials.add_entry("Own material", material_handle);
    }
    doc.objects.insert(material_handle, ObjectType::Material(Box::new(material)));

    let mut text = Text::with_value("as read", Vector3::new(1.0, 2.0, 0.0)).with_height(2.5);
    text.style = "Own style".into();
    let made = [
        ("line", EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0))),
        ("circle", EntityType::Circle(Circle::from_coords(5.0, 5.0, 0.0, 3.0))),
        ("text", EntityType::Text(Box::new(text))),
        (
            "light polyline",
            EntityType::LwPolyline(LwPolyline::from_points(vec![
                Vector2::new(0.0, 0.0),
                Vector2::new(4.0, 0.0),
                Vector2::new(4.0, 3.0),
            ])),
        ),
        ("block reference", EntityType::Insert(Box::new(Insert::new("Own block", Vector3::new(7.0, 8.0, 0.0))))),
    ];
    let drawn: Vec<(&'static str, Handle)> = made
        .into_iter()
        .map(|(kind, mut entity)| {
            let common = entity.common_mut();
            common.layer = "Own".into();
            common.linetype = "Own line".into();
            if version >= DxfVersion::AC1021 {
                common.material_flags = 3;
                common.material_handle = Some(material_handle);
            }
            (kind, doc.add_entity(entity).unwrap())
        })
        .collect();
    let handles: Vec<Handle> = drawn.iter().map(|(_, handle)| *handle).collect();
    let reactor = doc.create_group("Own group", &handles).unwrap();
    for handle in &handles {
        doc.ensure_xrecord(*handle, "Own data");
    }
    let file = write(&doc);
    let records = Records::of(&file);
    for (kind, handle) in &drawn {
        let common = records.common(handle.value());
        assert_eq!(common.reactors, [reactor.value()], "{version:?}: {kind}: its reactor");
        assert!(common.xdictionary_handle.is_some(), "{version:?}: {kind}: its dictionary");
        assert_ne!(common.linetype_handle, 0, "{version:?}: {kind}: its line type");
        let named = (version >= DxfVersion::AC1021).then_some(material_handle.value());
        assert_eq!(common.material_handle, named, "{version:?}: {kind}: its material");
    }
    Source { file, drawn }
}

/// What a caller changes: something of the record's own, or something that
/// every record has. A comparison of either alone misses the other.
#[derive(Copy, Clone, Debug)]
enum Change {
    Shape,
    Color,
    Layer,
    LineWeight,
    Hidden,
}

const CHANGES: [Change; 5] =
    [Change::Shape, Change::Color, Change::Layer, Change::LineWeight, Change::Hidden];

fn change(entity: &mut EntityType, change: Change) {
    match change {
        Change::Shape => match entity {
            EntityType::Line(line) => line.end = Vector3::new(25.0, 1.0, 0.0),
            EntityType::Circle(circle) => circle.radius = 12.5,
            EntityType::Text(text) => text.value = "as changed".into(),
            EntityType::LwPolyline(polyline) => polyline.vertices[1].location = Vector2::new(9.0, -2.0),
            EntityType::Insert(insert) => insert.insert_point = Vector3::new(70.0, 80.0, 0.0),
            other => panic!("{other:?}"),
        },
        Change::Color => entity.common_mut().color = Color::Index(3),
        Change::Layer => entity.common_mut().layer = "Other".into(),
        Change::LineWeight => entity.common_mut().line_weight = LineWeight::W0_50,
        Change::Hidden => entity.common_mut().invisible = true,
    }
}

/// The values that the changes above touch.
fn values(entity: &EntityType) -> String {
    let shape = match entity {
        EntityType::Line(line) => format!("{:?}", line.end),
        EntityType::Circle(circle) => format!("{:?}", circle.radius),
        EntityType::Text(text) => text.value.clone(),
        EntityType::LwPolyline(polyline) => format!("{:?}", polyline.vertices[1].location),
        EntityType::Insert(insert) => format!("{:?}", insert.insert_point),
        other => panic!("{other:?}"),
    };
    let common = entity.common();
    format!("{shape} {:?} {} {:?} hidden {}", common.color, common.layer, common.line_weight, common.invisible)
}

/// A way by which a caller changes one entity of a drawing: the drawing read
/// from `source`, with the entity at the handle changed.
type Way = fn(&[u8], Reading, Handle, &mut dyn FnMut(&mut EntityType)) -> CadDocument;

/// Each kind, each change, each format and each way of reading by one `way`:
/// the saved file has what the drawing was given, and every other record of
/// these kinds is still its source's by the bytes.
fn check_way(name: &str, way: Way) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = source(version);
        let before = Records::of(&source.file);
        for reading in READINGS {
            let as_read = read(&source.file, reading);
            for &(kind, handle) in &source.drawn {
                for what in CHANGES {
                    let mut wanted = as_read.get_entity(handle).expect("entity").clone();
                    let old = values(&wanted);
                    change(&mut wanted, what);
                    let wanted = values(&wanted);
                    assert_ne!(wanted, old, "{kind} {what:?}: the change changes something");
                    let doc = way(&source.file, reading, handle, &mut |entity| change(entity, what));
                    let held = values(doc.get_entity(handle).expect("the entity is in the document"));
                    assert_eq!(held, wanted, "{name}: {kind} {what:?}: the document holds the change");
                    let file = write(&doc);
                    let after = Records::of(&file);
                    let saved = read(&file, Reading::Ordinary);
                    let saved = saved.get_entity(handle).map_or_else(|| "nothing".to_owned(), values);
                    let is_old = after.holds(handle.value())
                        && after.bytes(handle.value()) == before.bytes(handle.value());
                    if is_old || saved != wanted {
                        let bytes = if is_old { "by its old bytes" } else { "not by its old bytes" };
                        wrong.push(format!(
                            "{version:?} {reading:?} {kind} {what:?}: saved {bytes} as [{saved}], changed to [{wanted}]"
                        ));
                    }
                    for (other, neighbour) in source.drawn.iter().filter(|(_, other)| *other != handle) {
                        let same = after.holds(neighbour.value())
                            && after.bytes(neighbour.value()) == before.bytes(neighbour.value());
                        assert!(same, "{name}: {version:?} {reading:?}: the {other} beside it was not changed");
                    }
                }
            }
        }
    }
    assert_none(&wrong);
}

// ── Ways by which a change can be missed ────────────────────────────────────

#[test]
fn a_record_taken_out_changed_and_restored_is_saved_as_changed() {
    check_way("remove_entity_arc, restore_entity_arc", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let mut taken = doc.remove_entity_arc(handle).expect("take out");
        change(Arc::make_mut(&mut taken));
        assert_eq!(doc.restore_entity_arc(taken), Some(handle));
        doc
    });
}

#[test]
fn a_record_taken_out_changed_and_put_in_the_place_of_its_copy_is_saved_as_changed() {
    check_way("remove_entity_arc, replace_entity_arc", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let mut taken = doc.remove_entity_arc(handle).expect("take out");
        assert_eq!(doc.restore_entity_arc(Arc::new((*taken).clone())), Some(handle));
        change(Arc::make_mut(&mut taken));
        assert!(doc.replace_entity_arc(handle, taken).is_some());
        doc
    });
}

/// `replace_entity_arc` hands out what it replaces.
#[test]
fn a_record_handed_out_by_a_replacement_changed_and_put_back_is_saved_as_changed() {
    check_way("replace_entity_arc twice", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let copy = Arc::new(doc.get_entity(handle).expect("entity").clone());
        let mut taken = doc.replace_entity_arc(handle, copy).expect("replace");
        change(Arc::make_mut(&mut taken));
        assert!(doc.replace_entity_arc(handle, taken).is_some());
        doc
    });
}

#[test]
fn a_record_changed_by_a_readings_visitor_is_saved_as_changed() {
    check_way("read_visiting", |source, reading, handle, change| {
        read_visiting(source, reading, |_, mut entity| {
            if entity.common().handle == handle {
                change(&mut entity);
            }
            Some(entity)
        })
    });
}

/// The visitor keeps the entity aside, and the caller puts it into the
/// document after the reading. Its block still lists it, or is told to again.
#[test]
fn a_record_that_a_visitor_kept_aside_is_saved_as_changed_when_it_is_restored() {
    check_way("read_visiting, restore_entity_arc", |source, reading, handle, change| {
        let mut aside = None;
        let mut doc = read_visiting(source, reading, |_, entity| {
            if entity.common().handle == handle {
                aside = Some(entity);
                return None;
            }
            Some(entity)
        });
        let mut entity = aside.expect("the visitor saw it");
        entity.common_mut().owner_handle = doc.header.model_space_block_handle;
        change(&mut entity);
        assert_eq!(doc.restore_entity_arc(Arc::new(entity)), Some(handle));
        list_again(&mut doc, handle);
        doc
    });
}

/// `remove_entity` gives the entity itself, not a copy, and takes it off its
/// block's list. A caller who lists it again can restore it.
#[test]
fn a_record_removed_for_good_changed_and_listed_again_is_saved_as_changed() {
    check_way("remove_entity, restore_entity_arc", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        // The dictionary that the entity owns would go with it.
        let kept = doc.objects.clone();
        let mut taken = doc.remove_entity(handle).expect("take out");
        doc.objects = kept;
        change(&mut taken);
        assert_eq!(doc.restore_entity_arc(Arc::new(taken)), Some(handle));
        list_again(&mut doc, handle);
        doc
    });
}

fn list_again(doc: &mut CadDocument, handle: Handle) {
    let listed = &mut doc.block_records.get_mut(MODEL).expect("model space").entity_handles;
    if !listed.contains(&handle) {
        listed.push(handle);
    }
}

/// `get_entity_mut` takes the bytes from the entity that is there, and the
/// caller then puts another in its place that has bytes of its own: the same
/// entity of a second reading of the drawing.
#[test]
fn a_record_of_a_second_reading_assigned_through_get_entity_mut_is_saved_as_changed() {
    check_way("*get_entity_mut = taken", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let mut taken = read(source, reading).remove_entity(handle).expect("take out");
        change(&mut taken);
        *doc.get_entity_mut(handle).expect("entity") = taken;
        doc
    });
}

#[test]
fn a_record_of_a_second_reading_assigned_through_entities_mut_is_saved_as_changed() {
    check_way("*entities_mut = taken", |source, reading, handle, change| {
        let mut taken = Some(read(source, reading).remove_entity(handle).expect("take out"));
        // `entities_mut` takes the bytes of every entity. Only the one below
        // is assigned, so the others come from a document it was not asked of.
        let mut own = read(source, reading);
        let mut other = own.clone();
        for entity in other.entities_mut() {
            if entity.common().handle == handle {
                let mut entity_taken = taken.take().expect("one entity has the handle");
                change(&mut entity_taken);
                *entity = entity_taken;
            }
        }
        let image = other.remove_entity_arc(handle).expect("assigned");
        assert!(own.replace_entity_arc(handle, image).is_some());
        own
    });
}

/// A transaction's image of the entity as it was before an edit has the bytes.
#[test]
fn a_record_from_a_transactions_images_is_saved_as_changed() {
    check_way("take_before_images, replace_entity_arc", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let recorder = doc.begin_entity_change_recording();
        doc.get_entity_mut(handle).expect("entity").common_mut().linetype_scale = 9.0;
        doc.end_entity_change_recording();
        let images = recorder.take_before_images();
        let image = images.into_iter().find(|(touched, _)| *touched == handle).expect("recorded").1;
        let mut image = image.expect("it was there before");
        change(Arc::make_mut(&mut image));
        assert!(doc.replace_entity_arc(handle, image).is_some());
        doc
    });
}

/// The same entity with a change, and with the very bytes it was read from.
fn changed_beside_its_bytes(image: &Arc<EntityType>, change: &mut dyn FnMut(&mut EntityType)) -> Arc<EntityType> {
    let mut changed = (**image).clone();
    change(&mut changed);
    changed.common_mut().raw_record = image.common().raw_record.clone();
    assert!(changed.common().raw_record.is_some(), "the bytes are there at the save");
    Arc::new(changed)
}

/// Nothing on the way takes the bytes from the entity, and the document was
/// never asked for it to be changed. A save has only its own comparison to
/// tell that the entity is not what was read.
#[test]
fn a_change_that_stands_beside_the_very_bytes_of_the_reading_is_saved() {
    check_way("replace_entity_arc, the bytes kept", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let image = doc.get_entity_arc(handle).expect("entity");
        assert!(doc.replace_entity_arc(handle, changed_beside_its_bytes(&image, change)).is_some());
        doc
    });
}

#[test]
fn a_change_of_an_undos_image_beside_its_bytes_is_saved() {
    check_way("take_before_images, the bytes kept", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let recorder = doc.begin_entity_change_recording();
        doc.get_entity_mut(handle).expect("entity").common_mut().linetype_scale = 9.0;
        doc.end_entity_change_recording();
        let images = recorder.take_before_images();
        let image = images.into_iter().find(|(touched, _)| *touched == handle).expect("recorded").1;
        let image = image.expect("it was there before");
        assert!(doc.replace_entity_arc(handle, changed_beside_its_bytes(&image, change)).is_some());
        doc
    });
}

/// `raw_record` is a public field. Bytes that a caller gives an entity again
/// say no more than those that never left it.
#[test]
fn a_record_whose_bytes_a_caller_gives_back_is_saved_as_changed() {
    check_way("raw_record", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let bytes = doc.get_entity(handle).expect("entity").common().raw_record.clone();
        assert!(bytes.is_some());
        let entity = doc.get_entity_mut(handle).expect("entity");
        change(entity);
        entity.common_mut().raw_record = bytes;
        doc
    });
}

// ── A change of what the record names, beside its own values ────────────────

/// Takes an entity out, changes it and puts it back.
fn put_back_changed(doc: &mut CadDocument, handle: Handle, change: impl FnOnce(&mut EntityType)) -> Option<Handle> {
    let mut taken = doc.remove_entity_arc(handle).expect("take out");
    change(Arc::make_mut(&mut taken));
    doc.restore_entity_arc(taken)
}

fn for_each_record(check: impl Fn(&Source, &Records, Reading, &'static str, Handle) -> Result<(), String>) {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = source(version);
        let before = Records::of(&source.file);
        for reading in READINGS {
            for &(kind, handle) in &source.drawn {
                if let Err(error) = check(&source, &before, reading, kind, handle) {
                    wrong.push(format!("{version:?} {reading:?} {kind}: {error}"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The record states its own handle. Under another one it states that.
#[test]
fn a_record_put_back_under_another_handle_states_that_handle() {
    for_each_record(|source, _, reading, _, handle| {
        let mut doc = read(&source.file, reading);
        let new = doc.allocate_handle();
        assert_eq!(put_back_changed(&mut doc, handle, |entity| entity.common_mut().handle = new), Some(new));
        let model = doc.block_records.get_mut(MODEL).expect("model space");
        for listed in model.entity_handles.iter_mut().filter(|listed| **listed == handle) {
            *listed = new;
        }
        let after = Records::of(&write(&doc));
        assert!(after.holds(new.value()), "the index has the new handle");
        let stated = after.common(new.value()).common.handle;
        if stated == new.value() { Ok(()) } else {
            Err(format!("the index gives {:X} a record that states {stated:X}", new.value()))
        }
    });
}

#[test]
fn a_record_put_back_into_another_block_names_that_block() {
    for_each_record(|source, _, reading, kind, handle| {
        let mut doc = read(&source.file, reading);
        let owner = doc.block_records.get("Other block").expect("block").handle;
        put_back_changed(&mut doc, handle, |entity| entity.common_mut().owner_handle = owner).expect("put back");
        doc.block_records.get_mut(MODEL).expect("model space").entity_handles.retain(|listed| *listed != handle);
        doc.block_records.get_mut("Other block").expect("block").entity_handles.push(handle);
        let after = Records::of(&write(&doc));
        assert!(after.holds(handle.value()), "{kind} is in the file");
        let common = after.common(handle.value());
        if (common.entity_mode, common.owner_handle) == (0, owner.value()) { Ok(()) } else {
            Err(format!("it states mode {} and owner {:X}, not {:X}", common.entity_mode, common.owner_handle, owner.value()))
        }
    });
}

/// `resolve_references` gives an object another handle where a table's record
/// has the same, and lets the entity name the new one. The old number in the
/// stored bytes would then lead to the table's record.
#[test]
fn a_record_whose_dictionary_got_a_new_handle_from_a_repair_names_the_new_one() {
    for_each_record(|source, _, reading, _, handle| {
        let mut doc = read(&source.file, reading);
        let old = doc.get_entity(handle).expect("entity").common().xdictionary_handle.expect("dictionary");
        let mut clash = Layer::new("Clash");
        clash.handle = old;
        doc.layers.add(clash).unwrap();
        doc.resolve_references();
        let new = doc.get_entity(handle).expect("entity").common().xdictionary_handle.expect("dictionary");
        assert_ne!(new, old, "the repair gave the dictionary another handle");
        assert!(matches!(doc.objects.get(&new), Some(ObjectType::Dictionary(_))));
        let named = Records::of(&write(&doc)).common(handle.value()).xdictionary_handle;
        if named == Some(new.value()) { Ok(()) } else {
            Err(format!("it names {named:X?} as its dictionary, not {:X}", new.value()))
        }
    });
}

// ── A repair ────────────────────────────────────────────────────────────────
//
// A record says where an entity stands in one of two ways: by a number, for
// model space or the active paper space, or by its owner's handle. A repair
// gives the entity the number that fits its owner.

/// The handle of model space written out says what the number says.
#[test]
fn control_a_repair_leaves_a_record_that_writes_out_model_space_as_it_is() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let source = source(version);
        let made = Records::of(&source.file);
        let model = read(&source.file, Reading::Ordinary).header.model_space_block_handle.value();
        let stated: Vec<(u64, Vec<u8>)> = source
            .drawn
            .iter()
            .map(|(_, handle)| (handle.value(), made.with_owner(handle.value(), 0, Some(model))))
            .collect();
        let file = with_records(&source.file, &stated);
        let before = Records::of(&file);
        for reading in READINGS {
            let mut doc = read(&file, reading);
            doc.repair();
            let after = Records::of(&write(&doc));
            for &(kind, handle) in &source.drawn {
                let common = before.common(handle.value());
                assert_eq!((common.entity_mode, common.owner_handle), (0, model), "{version:?} {kind}: the source");
                if after.bytes(handle.value()) != before.bytes(handle.value()) {
                    wrong.push(format!("{version:?} {reading:?} {kind}: made anew after a repair"));
                }
            }
        }
    }
    assert_none(&wrong);
}

/// The number of the active paper space on an entity that another layout
/// lists. The repair puts the entity where the layout is, and its old record
/// would say otherwise.
#[test]
fn a_record_that_names_the_active_paper_space_for_another_layout_is_made_anew_after_a_repair() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let mut doc = CadDocument::with_version(version);
        doc.add_layout("Second").expect("layout");
        let line = EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0));
        let line = doc.add_entity_to_layout(line, "Second").expect("line");
        let made = write(&doc);
        let records = Records::of(&made);
        let layout = records.common(line.value()).owner_handle;
        assert_ne!(layout, 0, "{version:?}: the layout is not the active one");
        let file = with_records(&made, &[(line.value(), records.with_owner(line.value(), 1, None))]);
        assert_eq!(Records::of(&file).common(line.value()).entity_mode, 1, "{version:?}: the source");
        for reading in READINGS {
            let mut doc = read(&file, reading);
            let owner = doc.get_entity(line).expect("line").common().owner_handle.value();
            assert_eq!(owner, layout, "{version:?} {reading:?}: the layout's list says whose the line is");
            doc.repair();
            let common = Records::of(&write(&doc)).common(line.value());
            if (common.entity_mode, common.owner_handle) != (0, layout) {
                wrong.push(format!(
                    "{version:?} {reading:?}: it states mode {} and owner {:X}, not {layout:X}",
                    common.entity_mode, common.owner_handle
                ));
            }
        }
    }
    assert_none(&wrong);
}

// ── Ways that take the bytes away, and what holds them ──────────────────────

#[test]
fn control_a_record_that_nobody_changed_goes_back_by_its_bytes() {
    for_each_record(|source, before, reading, _, handle| {
        let mut documents = vec![("untouched", read(&source.file, reading))];
        let mut doc = read(&source.file, reading);
        let taken = doc.remove_entity_arc(handle).expect("take out");
        assert_eq!(doc.restore_entity_arc(taken), Some(handle));
        documents.push(("taken out and put back", doc));
        documents.push(("visited", read_visiting(&source.file, reading, |_, entity| Some(entity))));
        for (way, doc) in documents {
            let kept = doc.get_entity(handle).expect("entity").common().raw_record.is_some();
            assert!(kept, "{way}: the entity has its stored bytes");
            if Records::of(&write(&doc)).bytes(handle.value()) != before.bytes(handle.value()) {
                return Err(format!("{way}: the record is another"));
            }
        }
        Ok(())
    });
}

#[test]
fn control_a_record_changed_in_the_document_is_saved_as_changed() {
    check_way("get_entity_mut", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        change(doc.get_entity_mut(handle).expect("entity"));
        doc
    });
}

/// Somebody else holds the image, so the change is made on a copy of it.
#[test]
fn control_a_shared_record_changed_and_put_back_is_saved_as_changed() {
    check_way("get_entity_arc, replace_entity_arc", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let mut image = doc.get_entity_arc(handle).expect("entity");
        change(Arc::make_mut(&mut image));
        assert!(doc.replace_entity_arc(handle, image).is_some());
        doc
    });
}

#[test]
fn control_a_record_of_a_cloned_document_is_saved_as_changed() {
    check_way("clone, get_entity_mut", |source, reading, handle, change| {
        let mut doc = read(source, reading).clone();
        change(doc.get_entity_mut(handle).expect("entity"));
        doc
    });
}

#[test]
fn control_a_record_added_again_is_saved_as_changed() {
    check_way("remove_entity, add_entity", |source, reading, handle, change| {
        let mut doc = read(source, reading);
        let kept = doc.objects.clone();
        let mut taken = doc.remove_entity(handle).expect("take out");
        doc.objects = kept;
        change(&mut taken);
        assert_eq!(doc.add_entity(taken).expect("add"), handle);
        doc
    });
}

/// The library's own calls that change an entity in the document: a mirroring,
/// another dictionary, a group.
#[test]
fn control_the_documents_own_changes_of_a_record_are_saved() {
    for_each_record(|source, before, reading, _, handle| {
        let mut doc = read(&source.file, reading);
        assert!(doc.mirror_entity(handle, Vector3::ZERO, Vector3::new(1.0, 2.0, 0.0)));
        if Records::of(&write(&doc)).bytes(handle.value()) == before.bytes(handle.value()) {
            return Err("the mirroring is lost".into());
        }

        let mut doc = read(&source.file, reading);
        let mut dictionary = Dictionary::new();
        dictionary.handle = doc.allocate_handle();
        dictionary.owner = handle;
        let new = dictionary.handle;
        doc.objects.insert(new, ObjectType::Dictionary(dictionary));
        doc.set_extension_dictionary(handle, new);
        let named = Records::of(&write(&doc)).common(handle.value()).xdictionary_handle;
        if named != Some(new.value()) {
            return Err(format!("it names {named:X?} as its dictionary, not {:X}", new.value()));
        }

        let mut doc = read(&source.file, reading);
        let group = doc.create_group("New group", &[handle]).expect("group");
        let named = Records::of(&write(&doc)).common(handle.value()).reactors;
        if !named.contains(&group.value()) {
            return Err(format!("the group {:X} is not among its reactors {named:X?}", group.value()));
        }
        Ok(())
    });
}

/// An entity that a block lists and that names another block goes to the one
/// that lists it: the writer looks at the two and not at the bytes.
#[test]
fn control_a_record_that_another_block_lists_names_that_block() {
    for_each_record(|source, _, reading, _, handle| {
        let mut doc = read(&source.file, reading);
        doc.block_records.get_mut(MODEL).expect("model space").entity_handles.retain(|listed| *listed != handle);
        let block = doc.block_records.get_mut("Other block").expect("block");
        block.entity_handles.push(handle);
        let block = block.handle;
        let named = Records::of(&write(&doc)).common(handle.value()).owner_handle;
        if named == block.value() { Ok(()) } else { Err(format!("it names {named:X}, not {:X}", block.value())) }
    });
}
