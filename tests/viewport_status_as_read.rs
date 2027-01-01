//! A viewport's word of flags says how its grid shows in every format from AC1015
//! on. It stays when something else of the viewport is changed, one layer more
//! frozen in it for instance. A drawing read as it is stored also keeps the bits
//! that the library's fields say otherwise or not at all.

mod stored_records;

use acadrust::entities::{EntityType, Viewport, ViewportStatusFlags};
use acadrust::tables::Layer;
use acadrust::types::DxfVersion::{self, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::{CadDocument, DxfReader, DxfWriter, Handle};
use stored_records::*;

const FORMATS: [DxfVersion; 6] = [AC1015, AC1018, AC1021, AC1024, AC1027, AC1032];
/// On, and some of the other flags, so that the word is found in the record.
const PLAIN: i32 = 0xA2A0;
const LOCKED: i32 = 0x4000;
/// An adaptive grid beyond the limits, as AutoCAD saves it in 2004.
const GRID: i32 = 0xC0000;
/// Without the bit that says "currently always enabled", and with one that has
/// no meaning here.
const UNUSUAL: i32 = (PLAIN | GRID | 0x100_0000) & !0x8000;

fn view(document: &mut CadDocument, handle: Handle) -> &mut Viewport {
    match document.get_entity_mut(handle) {
        Some(EntityType::Viewport(view)) => view,
        other => panic!("not a viewport: {other:?}"),
    }
}

fn long(value: i32) -> Bits {
    [vec![false; 2], bits_of(&value.to_le_bytes())].concat()
}

fn has_status(file: &[u8], handle: Handle, status: i32) -> bool {
    let sought = long(status);
    Stored::open(file)
        .record(handle.value())
        .bits
        .windows(sought.len())
        .any(|bits| bits == sought)
}

fn add_layer(document: &mut CadDocument) -> Handle {
    let mut layer = Layer::new("Frozen");
    layer.handle = document.allocate_handle();
    let handle = layer.handle;
    document.layers.add(layer).unwrap();
    handle
}

/// A drawing with a viewport that states `status`, and the viewport's handle.
fn source(version: DxfVersion, status: i32) -> (Vec<u8>, Handle) {
    let mut document = CadDocument::with_version(version);
    let mut made = Viewport::new();
    made.id = 2;
    made.status = ViewportStatusFlags::from_bits(PLAIN);
    let handle = document
        .add_entity_to_layout(EntityType::Viewport(Box::new(made)), "Layout1")
        .unwrap();
    let stored = Stored::open(&write(&document));
    let mut record = stored.record(handle.value());
    let plain = long(PLAIN);
    let at = record
        .bits
        .windows(plain.len())
        .position(|bits| bits == plain)
        .expect("the word in the record");
    record.replace(at..at + plain.len(), &long(status));
    (stored.with_records(&[record]), handle)
}

#[test]
fn a_viewport_with_one_layer_more_frozen_keeps_its_flags() {
    let mut faults = Vec::new();
    for version in FORMATS {
        for (status, ways) in [(PLAIN | GRID, &WAYS[..]), (UNUSUAL, &[Way::Stored])] {
            let (file, handle) = source(version, status);
            for &way in ways {
                let mut document = read(&file, way);
                let before = view(&mut read(&file, way), handle).clone();
                let layer = add_layer(&mut document);
                view(&mut document, handle).frozen_layers.push(layer);
                let written = write(&document);
                if !has_status(&written, handle, status) {
                    faults.push(format!(
                        "{version:?} {way:?}: {status:X} is gone with a layer more frozen"
                    ));
                }
                let mut now = view(&mut read(&written, way), handle).clone();
                assert_eq!(
                    now.frozen_layers.pop(),
                    Some(layer),
                    "{version:?}: the layer"
                );
                now.common.clone_from(&before.common);
                assert_eq!(
                    now, before,
                    "{version:?} {way:?}: nothing else of the viewport is another"
                );

                let dxf = DxfWriter::new(&document).write_to_vec().unwrap();
                let mut in_dxf = DxfReader::from_reader(std::io::Cursor::new(dxf))
                    .unwrap()
                    .read()
                    .unwrap();
                if view(&mut in_dxf, handle).grid_flags != before.grid_flags {
                    faults.push(format!(
                        "{version:?} {way:?}: the DXF shows the grid otherwise"
                    ));
                }

                view(&mut document, handle).status.locked = true;
                if !has_status(&write(&document), handle, status | LOCKED) {
                    faults.push(format!(
                        "{version:?} {way:?}: {status:X} is not kept beside a flag that is set"
                    ));
                }
            }
        }
    }
    assert_none(&faults);
}
