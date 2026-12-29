//! From AC1018 on the list of a drawing's classes states for each class how many
//! objects of it the file holds. A drawing that is read and saved states what
//! its written file holds, whether the save encodes a record anew or copies the
//! bytes it was read from.
//!
//! The objects are counted in the written file's own records, by the number of
//! the class, and not in the library's document.

mod stored_records;

use acadrust::classes::DxfClass;
use acadrust::entities::{EntityType, Wipeout};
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
    EntityType::Wipeout(Wipeout::rectangular(Vector3::new(1.0, 2.0, 0.0), 3.0, 4.0))
}

/// What the list of a file states for a class, and how many records of it the
/// file holds.
#[derive(Debug, PartialEq)]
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
    document.get_entity_mut(handle).expect("a wipeout").common_mut().color = Color::Index(3);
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
    let expected = Class { stated: 3, held: 3, not_loaded: false };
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
    let expected = Class { stated: 4, held: 4, not_loaded: false };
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
    check(7, Class { stated: 3, held: 3, not_loaded: false }, |document, handles| {
        handles.into_iter().for_each(|handle| recolour(document, handle));
    });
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
