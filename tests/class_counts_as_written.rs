//! From AC1018 on the list of a drawing's classes states for each class how many
//! objects of it the file holds. A drawing that is read and saved states what
//! its written file holds, whether the save encodes a record anew or copies the
//! bytes it was read from.
//!
//! The list also states for each class whether its program was not loaded when the
//! drawing was last saved. AutoCAD states that beside objects that it stores in
//! the class's own form, and it stays whatever is done to them.
//!
//! The objects are counted in the written file's own records, by the number of
//! the class, and not in the library's document.

mod stored_records;

use acadrust::classes::DxfClass;
use acadrust::entities::{AttributeEntity, EntityType, Insert, Wipeout};
use acadrust::objects::{
    ClassObject, ClassObjectData, DataObject, DataObjectData, Dictionary, DictionaryVariable, IdBuffer, LayerIndex,
    LayerIndexEntry, ObjectType, SpatialIndex,
};
use acadrust::tables::BlockRecord;
use acadrust::types::DxfVersion::{self, AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::types::{Color, Vector3};
use acadrust::{CadDocument, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 5] = [AC1018, AC1021, AC1024, AC1027, AC1032];
/// A class of drawn records: one that nobody changed goes back by its bytes.
const COPIED: &str = "AcDbWipeout";
/// Two classes whose records are written under a number of the format's own.
const NUMBERED: [(&str, &str, i16); 2] =
    [("LAYOUT", "AcDbLayout", LAYOUT), ("ACDBPLACEHOLDER", "AcDbPlaceHolder", PLACEHOLDER)];

fn wipeout() -> EntityType {
    EntityType::Wipeout(Box::new(Wipeout::rectangular(Vector3::new(1.0, 2.0, 0.0), 3.0, 4.0)))
}

/// What the list of a file states for a class, and how many records of it the
/// file holds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Class {
    stated: i32,
    held: i32,
    /// The bit that says that the class's program was not loaded.
    not_loaded: bool,
}

fn class(file: &[u8], name: &str) -> Class {
    let stored = Stored::open(file);
    let classes = stored.classes();
    let mut entries = classes.iter().filter(|class| class.cpp_class_name == name);
    let entry = entries.next().unwrap_or_else(|| panic!("the class {name}"));
    assert!(entries.next().is_none(), "one entry for {name}");
    let own = NUMBERED.iter().find(|numbered| numbered.1 == name).map(|numbered| numbered.2);
    let is_of_it = |record: &&Record| record.code == entry.class_number || Some(record.code) == own;
    let held = stored.records().iter().filter(is_of_it).count() as i32;
    Class { stated: entry.instance_count, held, not_loaded: entry.was_zombie }
}

/// The drawing with this number and this bit in the entry of a class. The entry
/// is added where the list has none.
fn stating(file: &[u8], (dxf, name): (&str, &str), stated: i32, not_loaded: bool) -> Vec<u8> {
    let stored = Stored::open(file);
    let mut classes = stored.classes();
    if !classes.iter().any(|class| class.cpp_class_name == name) {
        let mut class = DxfClass::new(dxf, name);
        class.class_number = classes.iter().map(|class| class.class_number).max().unwrap_or(499) + 1;
        classes.push(class);
    }
    let entry = classes.iter_mut().find(|class| class.cpp_class_name == name).unwrap();
    entry.instance_count = stated;
    entry.was_zombie = not_loaded;
    stored.with_classes(&classes)
}

/// A drawing with three wipeouts, whose class states `stated` of them and that
/// its program was not loaded.
fn with_three(version: DxfVersion, stated: i32) -> (Vec<u8>, [Handle; 3]) {
    let mut document = CadDocument::with_version(version);
    let handles = [(); 3].map(|()| document.add_entity(wipeout()).unwrap());
    let file = stating(&write(&document), ("WIPEOUT", COPIED), stated, true);
    assert_eq!(class(&file, COPIED), Class { stated, held: 3, not_loaded: true }, "{version:?}: the source");
    (file, handles)
}

fn recolour(document: &mut CadDocument, handle: Handle) {
    document.get_entity_mut(handle).expect("the entity").common_mut().color = Color::Index(3);
}

/// The class of the wipeouts after `change`, in each format and way of reading.
fn check(stated: i32, expected: Class, change: impl Fn(&mut CadDocument, [Handle; 3])) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let (source, handles) = with_three(version, stated);
        for way in WAYS {
            let mut document = read(&source, way);
            change(&mut document, handles);
            let now = class(&write(&document), COPIED);
            if now != expected {
                faults.push(format!("{version:?} {way:?}: {now:?}, not {expected:?}"));
            }
        }
    }
    assert_none(&faults);
}

/// Two are copied and one is encoded anew.
#[test]
fn a_class_of_which_one_object_is_changed_states_all_its_objects() {
    let expected = Class { stated: 3, held: 3, not_loaded: true };
    check(3, expected, |document, handles| recolour(document, handles[1]));
}

/// Two are copied and the third is gone: the source's number is no longer true,
/// though nothing of the class is encoded anew.
#[test]
fn a_class_of_which_one_object_is_taken_out_states_those_that_are_left() {
    let expected = Class { stated: 2, held: 2, not_loaded: true };
    check(3, expected, |document, handles| {
        document.remove_entity(handles[1]).expect("a wipeout");
    });
}

/// Three are copied and one is encoded for the first time.
#[test]
fn a_class_to_which_an_object_is_added_states_all_its_objects() {
    let expected = Class { stated: 4, held: 4, not_loaded: true };
    check(3, expected, |document, _| {
        document.add_entity(wipeout()).unwrap();
    });
}

/// A drawing without a drawn record, in which nothing is copied. Its layouts and
/// placeholders are stated as many as they are.
fn with_numbered(version: DxfVersion, not_loaded: bool) -> Vec<u8> {
    let mut file = write(&CadDocument::with_version(version));
    for (dxf, name, code) in NUMBERED {
        let held = Stored::open(&file).records().iter().filter(|record| record.code == code).count() as i32;
        file = stating(&file, (dxf, name), held, not_loaded);
        assert_eq!(class(&file, name), Class { stated: held, held, not_loaded }, "{version:?}: the source");
        assert!(held > 0, "{version:?}: an object of {name}");
    }
    file
}

fn check_numbered(change: impl Fn(&mut CadDocument), more_layouts: i32) {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = with_numbered(version, false);
        for way in WAYS {
            let mut document = read(&source, way);
            change(&mut document);
            let written = write(&document);
            for (_, name, code) in NUMBERED {
                let now = class(&written, name);
                let more = if code == LAYOUT { more_layouts } else { 0 };
                assert_eq!(now.held, class(&source, name).held + more, "{version:?} {way:?}: objects of {name}");
                if now.stated != now.held {
                    faults.push(format!("{version:?} {way:?}: {name}: {now:?}"));
                }
            }
        }
    }
    assert_none(&faults);
}

#[test]
fn layouts_and_placeholders_are_stated_as_many_as_the_file_holds() {
    check_numbered(|_| {}, 0);
}

/// The number is counted in the file that is written and not kept from the one
/// that was read.
#[test]
fn an_added_layout_is_stated_with_the_others() {
    check_numbered(
        |document| {
            document.add_layout("Added").expect("add a layout");
        },
        1,
    );
}

/// The number that the source states stays while nobody changed anything of the
/// class, also where it is not the number of its objects.
#[test]
fn control_a_class_of_which_nothing_is_changed_keeps_the_sources_number() {
    for stated in [3, 7] {
        check(stated, Class { stated, held: 3, not_loaded: true }, |_, _| {});
    }
}

#[test]
fn control_a_class_whose_objects_are_all_changed_states_their_number() {
    check(7, Class { stated: 3, held: 3, not_loaded: true }, |document, handles| {
        handles.into_iter().for_each(|handle| recolour(document, handle));
    });
}

/// An object, unlike an entity, is encoded anew in every save.
#[test]
fn a_class_of_objects_keeps_that_its_program_was_not_loaded() {
    const VARIABLES: (&str, &str) = ("DICTIONARYVAR", "AcDbDictionaryVar");
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        let mut variable = DictionaryVariable::new("First", "1");
        variable.handle = document.allocate_handle();
        variable.owner_handle = document.header.named_objects_dict_handle;
        document.named_objects_dictionary_mut().unwrap().add_entry("FIRST", variable.handle);
        let handle = variable.handle;
        document.objects.insert(handle, ObjectType::DictionaryVariable(variable));
        let file = write(&document);
        let held = class(&file, VARIABLES.1).held;
        let source = stating(&file, VARIABLES, held, true);
        let expected = Class { stated: held, held, not_loaded: true };
        assert_eq!(class(&source, VARIABLES.1), expected, "{version:?}: the source");
        for way in WAYS {
            let mut document = read(&source, way);
            let unchanged = class(&write(&document), VARIABLES.1);
            let Some(ObjectType::DictionaryVariable(variable)) = document.objects.get_mut(&handle) else {
                panic!("the variable");
            };
            variable.value = "2".into();
            let changed = class(&write(&document), VARIABLES.1);
            if [unchanged, changed] != [expected; 2] {
                faults.push(format!("{version:?} {way:?}: {unchanged:?}, then {changed:?}"));
            }
        }
    }
    assert_none(&faults);
}

/// A drawing can list a class of which it has no object. What it states of that
/// class's program is no less its own. In another format the class is marked as
/// one whose program was not loaded.
#[test]
fn a_class_without_an_object_keeps_whether_its_program_was_loaded() {
    const UNUSED: (&str, &str) = ("UNUSED", "AcDbUnused");
    let mut faults = Vec::new();
    for version in FORMATS {
        for not_loaded in [false, true] {
            let source = stating(&write(&CadDocument::with_version(version)), UNUSED, 0, not_loaded);
            let expected = Class { stated: 0, held: 0, not_loaded };
            for way in WAYS {
                let now = class(&write(&read(&source, way)), UNUSED.1);
                if now != expected {
                    faults.push(format!("{version:?} {way:?}: {now:?}, not {expected:?}"));
                }
                let other = if version == AC1032 { AC1027 } else { AC1032 };
                let elsewhere = class(&saved_as(&source, way, other), UNUSED.1);
                if !elsewhere.not_loaded {
                    faults.push(format!("{version:?} {way:?}, saved as {other:?}: {elsewhere:?}"));
                }
            }
        }
    }
    assert_none(&faults);
}

/// Whether the program of a class was loaded is taken from the source for the
/// two classes, whatever number is stated for them.
#[test]
fn control_the_classes_of_layouts_and_placeholders_keep_whether_their_program_was_loaded() {
    for version in FORMATS {
        for not_loaded in [false, true] {
            let source = with_numbered(version, not_loaded);
            for way in WAYS {
                let written = write(&read(&source, way));
                for (_, name, _) in NUMBERED {
                    assert_eq!(class(&written, name).not_loaded, not_loaded, "{version:?} {way:?}: {name}");
                }
            }
        }
    }
}

/// A source that states another number of its layouts and its placeholders than
/// it holds.
fn wrongly_numbered(version: DxfVersion) -> Vec<u8> {
    let mut file = with_numbered(version, false);
    for (dxf, name, _) in NUMBERED {
        let held = class(&file, name).held;
        file = stating(&file, (dxf, name), held + 4, false);
        assert_eq!(class(&file, name), Class { stated: held + 4, held, not_loaded: false }, "{version:?}: the source");
    }
    file
}

#[test]
fn a_wrong_number_of_layouts_and_placeholders_stays_while_there_are_as_many() {
    for version in FORMATS {
        let source = wrongly_numbered(version);
        for way in WAYS {
            let written = write(&read(&source, way));
            for (_, name, _) in NUMBERED {
                assert_eq!(class(&written, name), class(&source, name), "{version:?} {way:?}: {name}");
            }
        }
    }
}

/// The source's number belongs to the file that was read. One in another format
/// states what it holds.
#[test]
fn a_wrong_number_of_layouts_and_placeholders_does_not_go_into_another_format() {
    let mut faults = Vec::new();
    for version in FORMATS {
        let source = wrongly_numbered(version);
        for way in WAYS {
            for target in FORMATS.into_iter().filter(|&target| target != version) {
                let written = saved_as(&source, way, target);
                for (_, name, _) in NUMBERED {
                    let now = class(&written, name);
                    if now.held == 0 || now.stated != now.held {
                        faults.push(format!("{version:?} {way:?} as {target:?}: {name}: {now:?}"));
                    }
                }
            }
        }
    }
    assert_none(&faults);
}

/// The cache that a program keeps of where the entities lie is not written, for
/// it is made anew when the drawing is opened. Its class then states none, also
/// beside a record that is copied. Two objects of another class serve as such
/// caches here, under its name: nothing of them is read.
#[test]
fn a_class_whose_objects_are_left_out_states_none() {
    const CACHE: (&str, &str) = ("SPATIAL_INDEX", "AcDbSpatialIndex");
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        document.add_entity(wipeout()).unwrap();
        let mut dictionary = Dictionary::new();
        dictionary.handle = document.allocate_handle();
        dictionary.owner = document.header.named_objects_dict_handle;
        for name in ["First", "Second"] {
            let mut object = DictionaryVariable::new(name, "1");
            object.handle = document.allocate_handle();
            object.owner_handle = dictionary.handle;
            dictionary.add_entry(name, object.handle);
            document.objects.insert(object.handle, ObjectType::DictionaryVariable(object));
        }
        document.named_objects_dictionary_mut().unwrap().add_entry("CACHES", dictionary.handle);
        document.objects.insert(dictionary.handle, ObjectType::Dictionary(dictionary));
        let stored = Stored::open(&write(&document));
        let mut classes = stored.classes();
        // From AC1027 on a new drawing's list has the class of the caches too:
        // that entry takes the other name, so that each name is there once.
        let place = |name: &str| classes.iter().position(|class| class.dxf_name == name);
        let (objects, caches) = (place("DICTIONARYVAR").expect("the class"), place(CACHE.0));
        let object = classes[objects].clone();
        (classes[objects].dxf_name, classes[objects].cpp_class_name) = (CACHE.0.into(), CACHE.1.into());
        if let Some(caches) = caches {
            (classes[caches].dxf_name, classes[caches].cpp_class_name) = (object.dxf_name, object.cpp_class_name);
        }
        let source = stored.with_classes(&classes);
        let Class { stated, held, .. } = class(&source, CACHE.1);
        assert!(stated == held && held >= 2, "{version:?}: the source states {stated} and holds {held}");
        for way in WAYS {
            let written = write(&read(&source, way));
            assert_eq!(class(&written, COPIED).held, 1, "{version:?} {way:?}: the record that is copied");
            let now = class(&written, CACHE.1);
            if (now.stated, now.held) != (0, 0) {
                faults.push(format!("{version:?} {way:?}: {now:?}"));
            }
        }
    }
    assert_none(&faults);
}

/// None is as many as none: a class of placeholders of which the file holds no
/// object keeps the source's number too.
#[test]
fn a_number_of_placeholders_stays_where_the_file_has_none() {
    const PLACEHOLDERS: (&str, &str) = ("ACDBPLACEHOLDER", "AcDbPlaceHolder");
    let expected = Class { stated: 7, held: 0, not_loaded: false };
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        // Each gives its place to an empty dictionary: what names it stays right.
        #[expect(clippy::iter_over_hash_type, reason = "each object is changed on its own")]
        for object in document.objects.values_mut() {
            if let ObjectType::PlaceHolder(placeholder) = object {
                let mut dictionary = Dictionary::new();
                (dictionary.handle, dictionary.owner) = (placeholder.handle, placeholder.owner);
                *object = ObjectType::Dictionary(dictionary);
            }
        }
        let source = stating(&write(&document), PLACEHOLDERS, 7, false);
        assert_eq!(class(&source, PLACEHOLDERS.1), expected, "{version:?}: the source");
        for way in WAYS {
            let now = class(&write(&read(&source, way)), PLACEHOLDERS.1);
            if now != expected {
                faults.push(format!("{version:?} {way:?}: {now:?}"));
            }
        }
    }
    assert_none(&faults);
}

/// A block reference that goes back with its attributes by the bytes of them all
/// is not encoded anew either. Once another one is changed, both count.
#[test]
fn a_class_whose_block_reference_is_copied_with_its_attributes_keeps_the_sources_number() {
    const VIEW: (&str, &str) = ("ACDBVIEWREPBLOCKREFERENCE", "AcDbViewRepBlockReference");
    let expected = Class { stated: 7, held: 2, not_loaded: true };
    let mut faults = Vec::new();
    for version in FORMATS {
        let mut document = CadDocument::with_version(version);
        // The library declares no such class, and without one it writes the
        // reference as a plain one.
        document.classes.add_or_update(DxfClass::new_entity(VIEW.0, VIEW.1));
        let mut block = BlockRecord::new("Tagged");
        block.handle = document.allocate_handle();
        block.block_entity_handle = document.allocate_handle();
        block.block_end_handle = document.allocate_handle();
        // Any entity serves for the viewport that the reference names.
        let mut insert = Insert::new("Tagged", Vector3::ZERO);
        insert.view_rep_handle = Some(block.block_entity_handle);
        insert.attributes.push(AttributeEntity::simple("TAG", "text"));
        document.block_records.add(block).unwrap();
        let references = [(); 2].map(|()| document.add_entity(EntityType::Insert(Box::new(insert.clone()))).unwrap());
        let source = stating(&write(&document), VIEW, 7, true);
        assert_eq!(class(&source, VIEW.1), expected, "{version:?}: the source");
        let mut document = read(&source, Way::Stored);
        let unchanged = write(&document);
        recolour(&mut document, references[1]);
        let changed = write(&document);
        for (written, copied, expected) in [(unchanged, 2, expected), (changed, 1, Class { stated: 2, ..expected })] {
            for reference in &references[..copied] {
                let [before, after] = [&source, &written].map(|file| Stored::open(file).record(reference.value()));
                assert_eq!(before, after, "{version:?}: the reference is copied");
            }
            let now = class(&written, VIEW.1);
            if now != expected {
                faults.push(format!("{version:?}, {copied} copied: {now:?}, not {expected:?}"));
            }
        }
    }
    assert_none(&faults);
}

/// The index caches and what the one of the layers lists.
const INDEXES: [(&str, &str); 3] =
    [("SPATIAL_INDEX", "AcDbSpatialIndex"), ("LAYER_INDEX", "AcDbLayerIndex"), ("IDBUFFER", "AcDbIdBuffer")];

/// Two lists of objects, which no index names yet, and the classes of `INDEXES`
/// with this bit and no version.
fn with_buffers(version: DxfVersion, not_loaded: bool) -> (Vec<u8>, [Handle; 2]) {
    let mut document = CadDocument::with_version(version);
    let buffers = [(); 2].map(|()| {
        let handle = document.allocate_handle();
        let data = DataObjectData::IdBuffer(IdBuffer::default());
        document.objects.insert(handle, ObjectType::DataObject(DataObject { handle, data, ..Default::default() }));
        handle
    });
    let mut file = write(&document);
    for (dxf, name) in INDEXES {
        let held = if dxf == "IDBUFFER" { 2 } else { 0 };
        file = stating(&file, (dxf, name), held, not_loaded);
    }
    let stored = Stored::open(&file);
    let mut classes = stored.classes();
    for class in classes.iter_mut().filter(|class| INDEXES.iter().any(|(dxf, _)| class.dxf_name == *dxf)) {
        (class.dwg_version, class.maintenance_version) = (0, 0);
    }
    (stored.with_classes(&classes), buffers)
}

/// A save leaves the index caches out. That says nothing of their programs.
#[test]
fn the_classes_of_the_indexes_that_a_save_leaves_out_keep_their_mark() {
    let mut faults = Vec::new();
    // A save to one of the formats before AC1027 keeps no class without a record.
    let formats = FORMATS.map(|version| (version, version)).into_iter().chain([(AC1018, AC1027), (AC1027, AC1032)]);
    for (version, to) in formats {
        for not_loaded in [false, true] {
            let (source, buffers) = with_buffers(version, not_loaded);
            for way in WAYS {
                let mut document = read(&source, way);
                document.version = to;
                let handle = document.allocate_handle();
                let data = ClassObjectData::SpatialIndex(SpatialIndex::default());
                let spatial = ClassObject { handle, data, ..Default::default() };
                document.objects.insert(handle, ObjectType::ClassObject(spatial));
                let entries = buffers
                    .map(|id_buffer| LayerIndexEntry { layer_count: 1, name: "0".into(), id_buffer })
                    .to_vec();
                let handle = document.allocate_handle();
                let data = DataObjectData::LayerIndex(LayerIndex { entries, ..Default::default() });
                document.objects.insert(handle, ObjectType::DataObject(DataObject { handle, data, ..Default::default() }));
                let written = write(&document);
                for (dxf, name) in INDEXES {
                    let now = class(&written, name);
                    if now != (Class { stated: 0, held: 0, not_loaded }) {
                        faults.push(format!("{version:?} as {to:?}, {way:?}, {not_loaded}: {dxf}: {now:?}"));
                    }
                }
            }
        }
    }
    assert_none(&faults);
}

/// Where a caller took the records out, their class is as any without one.
#[test]
fn the_class_of_lists_that_are_taken_out_is_marked() {
    let (source, buffers) = with_buffers(AC1032, false);
    let mut document = read(&source, Way::Ordinary);
    document.objects.retain(|handle, _| !buffers.contains(handle));
    let now = class(&write(&document), "AcDbIdBuffer");
    assert_eq!(now, Class { stated: 0, held: 0, not_loaded: true });
}
