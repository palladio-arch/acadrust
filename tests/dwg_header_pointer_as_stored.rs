//! From R2013 on the header of a DWG has a pointer to a dictionary behind that to
//! the visual styles. It comes back as it is stored while the dictionary is there.

mod stored_records;

use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::objects::{Dictionary, ObjectType};
use acadrust::types::DxfVersion::{AC1027, AC1032};
use acadrust::{CadDocument, Handle};
use stored_records::*;

/// The pointer to the visual styles and the one behind it.
fn pair(visual_styles: Handle, behind: Handle) -> Bits {
    [visual_styles, behind]
        .into_iter()
        .flat_map(|handle| reference(5, handle.value()))
        .collect()
}

fn places(part: &[u8], sought: &[bool]) -> Vec<usize> {
    let bits = bits_of(part);
    let windows = bits.windows(sought.len()).enumerate();
    windows
        .filter(|(_, window)| *window == sought)
        .map(|(at, _)| at)
        .collect()
}

/// The file with another pointer in the place of the empty one.
fn with_pointer(file: &[u8], visual_styles: Handle, to: Handle) -> Vec<u8> {
    let part = section(file, HEADER);
    let size = i32::from_le_bytes(part[16..20].try_into().unwrap()) as usize;
    let start = [20, 24]
        .into_iter()
        .find(|start| {
            let end = start + size;
            part[end..end + 2] == crc16(CRC16_SEED, &part[16..end]).to_le_bytes()
        })
        .expect("the sum of the head");
    let empty = pair(visual_styles, Handle::NULL);
    let [at] = places(&part, &empty)[..] else {
        panic!("one pointer to the visual styles and an empty one")
    };
    let mut bits = bits_of(&part);
    bits.splice(at..at + empty.len(), pair(visual_styles, to));
    let mut changed = bytes_of(&bits);
    // The pointer grew by whole bytes, which the size counts.
    let size = size + changed.len() - part.len();
    changed[16..20].copy_from_slice(&(size as i32).to_le_bytes());
    let sum = crc16(CRC16_SEED, &changed[16..start + size]);
    changed[start + size..start + size + 2].copy_from_slice(&sum.to_le_bytes());
    with_parts(file, &[(HEADER, &changed)])
}

#[test]
fn the_pointer_behind_the_visual_styles_stays_with_its_dictionary() {
    for version in [AC1027, AC1032] {
        let mut document = CadDocument::with_version(version);
        let handle = document.allocate_handle();
        let root = document.header.named_objects_dict_handle;
        let mut dictionary = Dictionary::new();
        (dictionary.handle, dictionary.owner) = (handle, root);
        document
            .objects
            .insert(handle, ObjectType::Dictionary(dictionary));
        let entries = document.named_objects_dictionary_mut().unwrap();
        entries.add_entry("PLACE", handle);
        let file = write(&document);
        let visual_styles = read(&file, Way::Stored).header.acad_visualstyle_dict_handle;
        assert!(!visual_styles.is_null(), "{version:?}");
        let source = with_pointer(&file, visual_styles, handle);
        let states = |file: &[u8], to: Handle| {
            places(&section(file, HEADER), &pair(visual_styles, to)).len() == 1
        };
        for way in WAYS {
            let mut document = read(&source, way);
            assert!(
                states(&write(&document), handle),
                "{version:?} {way:?}: unchanged"
            );
            document.objects.remove(&handle);
            let root = document.named_objects_dictionary_mut().unwrap();
            root.entries.retain(|(_, entry)| *entry != handle);
            assert!(
                states(&write(&document), Handle::NULL),
                "{version:?} {way:?}: without the dictionary"
            );
        }
    }
}
