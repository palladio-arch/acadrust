//! A layer stores its transparency as a number in extended data under the
//! application `AcCmTransparency`, and more than one number says the same
//! transparency. These tests show which number the library writes for a layer.
//!
//! The number is the first item of the application's data. A number further on
//! in a DWG file is no transparency to the library. What a file holds is read
//! here from the layer's own record, and only afterwards through a document.

use std::io::Cursor;

use acadrust::entities::{EntityType, Line};
use acadrust::io::dwg::crc::{crc16, CRC16_SEED};
use acadrust::io::dwg::dwg_reader::DwgFileHeaderInfo;
use acadrust::io::dwg::dwg_stream_readers::handle_reader::read_handles;
use acadrust::io::dwg::dwg_stream_readers::object_reader::common::{OBJ_APPID, OBJ_LAYER, OBJ_LINE};
use acadrust::io::dwg::dwg_stream_readers::object_reader::DwgObjectReader;
use acadrust::io::dwg::file_headers::{DwgFileHeaderWriterAC18, DwgFileHeaderWriterAC21};
use acadrust::tables::{AppId, Layer};
use acadrust::types::{Handle, Transparency};
use acadrust::xdata::{ExtendedData, ExtendedDataRecord, XDataValue};
use acadrust::DxfVersion::{self, AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfReader, DxfWriter};

const APP: &str = "AcCmTransparency";
const DESCRIPTION: &str = "AcAecLayerStandard";
const ZEBRA: &str = "ZEBRA";
const AARDVARK: &str = "AARDVARK";
const OBJECTS: &str = "AcDb:AcDbObjects";

/// A layer that other layers' data refer to, by its handle.
const REFERRED: &str = "REFERRED";
const REFERRED_HANDLE: u64 = 0x1234;

/// Every format in which the library writes extended data of a layer. AC1009
/// keeps its layers in a table without extended data.
const VERSIONS: [DxfVersion; 8] = [AC1012, AC1014, AC1015, AC1018, AC1021, AC1024, AC1027, AC1032];

const OPAQUE: Transparency = Transparency::Explicit(0);
const T_32: Transparency = Transparency::Explicit(32);
const T_33: Transparency = Transparency::Explicit(33);
const CLEAR: Transparency = Transparency::Explicit(255);
const BY_BLOCK: Transparency = Transparency::ByBlock;
const BY_LAYER: Transparency = Transparency::ByLayer;

/// The library's own number for a transparency.
fn own(transparency: Transparency) -> u32 {
    match transparency {
        Transparency::ByLayer => 0,
        Transparency::ByBlock => 0x0100_0000,
        Transparency::Explicit(amount) => 0x0200_0000 | u32::from(255 - amount),
    }
}

// ── The numbers, and what the library reads from each ───────────────────────

const ZERO: &[(u32, Transparency)] = &[(0, OPAQUE)];
/// Highest byte 2, with bits set that say nothing of the amount.
const OUTRIGHT: &[(u32, Transparency)] = &[(0x0212_34DF, T_32), (0x02FF_FFFF, OPAQUE)];
const HIGHEST_BYTE_3: &[(u32, Transparency)] = &[
    (0x0300_00DF, T_32),
    (0x0300_00FF, OPAQUE),
    (0x0300_0000, CLEAR),
    (0x0312_34DE, T_33),
];
const FOR_BY_BLOCK: &[(u32, Transparency)] = &[(0x0100_00DF, BY_BLOCK), (0x01FF_FFFF, BY_BLOCK)];
const NOT_DECODED: &[(u32, Transparency)] = &[
    (0x0400_00DF, OPAQUE),
    (0x0000_00DF, OPAQUE),
    (0x8000_0000, OPAQUE),
    (0xFF00_00FF, OPAQUE),
    // The lowest bits of the highest byte are those of a number that is decoded.
    (0x0500_00DF, OPAQUE),
    (0x0600_00DF, OPAQUE),
    (0x1100_00DF, OPAQUE),
    (0x8200_00DF, OPAQUE),
];
/// The numbers the library writes itself.
const LIBRARYS_OWN: &[(u32, Transparency)] = &[
    (0x0200_00FF, OPAQUE),
    (0x0200_00DF, T_32),
    (0x0200_0000, CLEAR),
    (0x0100_0000, BY_BLOCK),
];

fn other_numbers() -> Vec<(u32, Transparency)> {
    [ZERO, OUTRIGHT, HIGHEST_BYTE_3, FOR_BY_BLOCK, NOT_DECODED].concat()
}

fn number(value: u32) -> XDataValue {
    XDataValue::Integer32(value as i32)
}

fn text(value: &str) -> XDataValue {
    XDataValue::String(value.into())
}

fn reference_to_a_layer() -> XDataValue {
    XDataValue::LayerName(REFERRED.into())
}

fn handle_item() -> XDataValue {
    XDataValue::Handle(Handle::new(REFERRED_HANDLE))
}

fn binary_item() -> XDataValue {
    XDataValue::BinaryData(vec![1, 0, 71, 255])
}

// ── A layer's data before a write, and what is to be written ────────────────

#[derive(Clone)]
struct Case {
    /// The items under the application; none when the layer has no such data.
    holds: Vec<XDataValue>,
    reads_as: Transparency,
    /// The transparency a caller gives the layer before the write.
    set: Option<Transparency>,
    writes: Vec<XDataValue>,
}

impl Case {
    /// Nobody changed the layer: its data is written as it is.
    fn kept(holds: Vec<XDataValue>, reads_as: Transparency) -> Self {
        Self { writes: holds.clone(), holds, reads_as, set: None }
    }

    /// The leading number gives way to the library's own for `set`.
    fn changed(holds: Vec<XDataValue>, reads_as: Transparency, set: Transparency) -> Self {
        assert!(matches!(holds[0], XDataValue::Integer32(_)));
        let mut writes = holds.clone();
        writes[0] = number(own(set));
        Self { holds, reads_as, set: Some(set), writes }
    }

    /// No number leads the data: the library's own for `set` goes to its head.
    fn headed(holds: Vec<XDataValue>, set: Transparency) -> Self {
        let mut writes = vec![number(own(set))];
        writes.extend(holds.iter().cloned());
        Self { holds, reads_as: OPAQUE, set: Some(set), writes }
    }

    /// The transparency read from the written data.
    fn reads_back_as(&self) -> Transparency {
        match self.set.unwrap_or(self.reads_as) {
            // Zero on a layer is read as opaque.
            BY_LAYER => OPAQUE,
            other => other,
        }
    }
}

fn kept(numbers: &[(u32, Transparency)]) -> Vec<Case> {
    numbers.iter().map(|&(n, says)| Case::kept(vec![number(n)], says)).collect()
}

/// Every number with every transparency that it does not say.
fn changed_numbers() -> Vec<Case> {
    let mut cases = Vec::new();
    for (n, says) in [other_numbers(), LIBRARYS_OWN.to_vec()].concat() {
        for set in [OPAQUE, T_32, T_33, CLEAR, BY_BLOCK, BY_LAYER] {
            if set != says {
                cases.push(Case::changed(vec![number(n)], says, set));
            }
        }
    }
    cases
}

/// Items behind the leading number, among them two more numbers and a
/// reference to a layer, which a file stores as a handle.
fn with_items_behind(lead: u32) -> Vec<XDataValue> {
    vec![
        number(lead),
        text("behind"),
        number(0x0300_00CC),
        XDataValue::Integer16(7),
        XDataValue::Real(91.25),
        reference_to_a_layer(),
        handle_item(),
        binary_item(),
        number(0),
    ]
}

/// Data in which a number stands, but not at the head.
fn led_by_another_item() -> Vec<Vec<XDataValue>> {
    vec![
        vec![text("first"), number(0x0200_00DF)],
        vec![text("first"), number(0), text("last")],
        vec![XDataValue::Integer16(5), number(0x0300_00CC), number(0x0100_0000)],
        vec![XDataValue::ControlString("{".into()), number(0x0400_00DF), XDataValue::ControlString("}".into())],
        vec![XDataValue::Real(2.5), number(0x0100_0000)],
        vec![reference_to_a_layer(), number(0x0300_00DF)],
        vec![handle_item(), number(0), binary_item(), reference_to_a_layer()],
    ]
}

fn without_a_number() -> Vec<Vec<XDataValue>> {
    vec![
        vec![text("first"), XDataValue::Real(2.5), text("last")],
        vec![XDataValue::Integer16(223)],
        vec![reference_to_a_layer(), handle_item(), binary_item()],
    ]
}

/// The sets include the numbers that stand further on in the data itself.
fn headed(data: Vec<Vec<XDataValue>>) -> Vec<Case> {
    let mut cases = Vec::new();
    for holds in data {
        for set in [T_32, T_33, BY_BLOCK, BY_LAYER] {
            cases.push(Case::headed(holds.clone(), set));
        }
    }
    cases
}

fn untouched(data: Vec<Vec<XDataValue>>) -> Vec<Case> {
    data.into_iter().map(|holds| Case::kept(holds, OPAQUE)).collect()
}

// ── A file's own bytes ──────────────────────────────────────────────────────

/// The bytes a DWG of this format stores for these items.
fn stored(version: DxfVersion, items: &[XDataValue]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for item in items {
        match item {
            XDataValue::String(s) if version >= AC1021 => {
                bytes.push(0);
                bytes.extend((s.encode_utf16().count() as u16).to_le_bytes());
                s.encode_utf16().for_each(|unit| bytes.extend(unit.to_le_bytes()));
            }
            XDataValue::String(s) => {
                assert!(s.is_ascii());
                // Length, then the number of code page 1252, high byte first.
                bytes.extend([0, s.len() as u8, 0, 30]);
                bytes.extend(s.as_bytes());
            }
            XDataValue::ControlString(s) => bytes.extend([2, u8::from(s == "}")]),
            XDataValue::Real(v) => {
                bytes.push(40);
                bytes.extend(v.to_le_bytes());
            }
            XDataValue::Integer16(v) => {
                bytes.push(70);
                bytes.extend(v.to_le_bytes());
            }
            XDataValue::Integer32(v) => {
                bytes.push(71);
                bytes.extend(v.to_le_bytes());
            }
            XDataValue::LayerName(name) => {
                assert_eq!(name, REFERRED);
                bytes.push(3);
                bytes.extend(REFERRED_HANDLE.to_be_bytes());
            }
            XDataValue::Handle(handle) => {
                bytes.push(5);
                bytes.extend(handle.value().to_be_bytes());
            }
            XDataValue::BinaryData(data) => {
                bytes.extend([4, data.len() as u8]);
                bytes.extend(data);
            }
            other => panic!("no layer of these tests holds {other:?}"),
        }
    }
    bytes
}

struct LayerRecord {
    name: String,
    handle: u64,
    /// Where the record begins in the objects' section.
    offset: usize,
    /// (application handle, application name, data), in the record's order.
    blocks: Vec<(u64, String, Vec<u8>)>,
}

impl LayerRecord {
    /// The data under the transparency's application, once for each time it is there.
    fn transparency_data(&self) -> Vec<&[u8]> {
        self.blocks
            .iter()
            .filter(|(_, app, _)| app.eq_ignore_ascii_case(APP))
            .map(|(_, _, data)| data.as_slice())
            .collect()
    }

    fn applications(&self) -> Vec<(&str, &[u8])> {
        self.blocks.iter().map(|(_, app, data)| (app.as_str(), data.as_slice())).collect()
    }
}

fn open(file: &[u8]) -> (DwgReader<Cursor<&[u8]>>, DwgFileHeaderInfo) {
    let mut reader = DwgReader::from_stream(Cursor::new(file));
    let info = reader.read_file_header().expect("DWG file header");
    (reader, info)
}

fn object_reader(file: &[u8]) -> (DxfVersion, DwgObjectReader) {
    let (mut reader, info) = open(file);
    let version = DxfVersion::from_version_string(&info.version_string);
    let mut handles =
        read_handles(&reader.get_section_buffer("AcDb:Handles", &info).unwrap()).unwrap();
    handles.values_mut().for_each(|offset| *offset -= info.objects_base_offset);
    let section = reader.get_section_buffer(OBJECTS, &info).unwrap();
    (version, DwgObjectReader::new(section, version, handles).unwrap())
}

/// The layers' records of a file, whose format is `version`.
fn layer_records(file: &[u8], version: DxfVersion) -> Vec<LayerRecord> {
    let (stored_version, objects) = object_reader(file);
    assert_eq!(stored_version, version, "format of the file");
    let mut handles = objects.handles();
    handles.sort_unstable();
    let mut applications = Vec::new();
    let mut layers = Vec::new();
    for handle in handles {
        let offset = objects.offset_for(handle).unwrap() as usize;
        let Ok((kind, mut bits)) = objects.read_record_at(offset) else {
            continue;
        };
        if kind != OBJ_APPID && kind != OBJ_LAYER {
            continue;
        }
        let common = objects.read_common_non_entity_data(&mut bits, kind).common;
        let name = bits.read_variable_text();
        bits.check_error().expect("table record");
        assert_eq!(common.handle, handle, "record of {name}");
        if kind == OBJ_APPID {
            applications.push((handle, name));
        } else {
            layers.push((name, handle, offset, common.eed_raw));
        }
    }
    layers
        .into_iter()
        .map(|(name, handle, offset, raw)| LayerRecord {
            name,
            handle,
            offset,
            blocks: raw
                .into_iter()
                .map(|(app, data)| {
                    let name = applications.iter().find(|(handle, _)| *handle == app);
                    let name = name.map_or("an unregistered application", |(_, name)| name.as_str());
                    (app, name.to_string(), data)
                })
                .collect(),
        })
        .collect()
}

fn record<'a>(layers: &'a [LayerRecord], name: &str) -> &'a LayerRecord {
    layers.iter().find(|layer| layer.name == name).unwrap_or_else(|| panic!("no layer {name}"))
}

/// Data of an application as a message shows it: a leading number, and all bytes.
fn shown(data: &[u8]) -> String {
    match data {
        [71, a, b, c, d, ..] => {
            format!("number {:#010X} in {data:02X?}", u32::from_le_bytes([*a, *b, *c, *d]))
        }
        _ => format!("no leading number in {data:02X?}"),
    }
}

// ── Documents ───────────────────────────────────────────────────────────────

fn write(document: &CadDocument) -> Vec<u8> {
    DwgWriter::write_to_vec(document).expect("write DWG")
}

fn read(file: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(file)).read().expect("read DWG")
}

fn register(document: &mut CadDocument, name: &str) {
    let mut app = AppId::new(name);
    app.handle = document.allocate_handle();
    document.app_ids.add(app).unwrap();
}

fn add_layer(document: &mut CadDocument, name: &str) -> Handle {
    let mut layer = Layer::new(name);
    let handle = document.allocate_handle();
    layer.handle = handle;
    document.layers.add(layer).unwrap();
    handle
}

fn attach(document: &mut CadDocument, handle: Handle, app: &str, values: Vec<XDataValue>) {
    let mut record = ExtendedDataRecord::new(app);
    record.values = values;
    document.set_object_xdata_record(handle, record);
}

fn set_transparency(document: &mut CadDocument, layer: &str, transparency: Transparency) {
    document.layers.get_mut(layer).unwrap().transparency = transparency;
}

fn layer_name(index: usize) -> String {
    format!("L{index}")
}

/// Gives a document one layer for each case, by the public way.
fn add_cases(document: &mut CadDocument, cases: &[Case]) {
    for (index, case) in cases.iter().enumerate() {
        let name = layer_name(index);
        let handle = add_layer(document, &name);
        if !case.holds.is_empty() {
            attach(document, handle, APP, case.holds.clone());
        }
        set_transparency(document, &name, case.set.unwrap_or(case.reads_as));
    }
}

fn add_referred_layer(document: &mut CadDocument) {
    let mut layer = Layer::new(REFERRED);
    layer.handle = Handle::new(REFERRED_HANDLE);
    document.layers.add(layer).unwrap();
}

fn new_document(version: DxfVersion, cases: &[Case]) -> CadDocument {
    let mut document = CadDocument::with_version(version);
    add_referred_layer(&mut document);
    add_cases(&mut document, cases);
    document
}

// ── Source files whose layers hold given bytes ──────────────────────────────

type SourceLayer = (String, Vec<(&'static str, Vec<u8>)>);

/// As [`new_document`] of one layer, whose data stands in the document's field
/// and was not set through its function. The library refuses to save a record
/// set through the function that it would have to cut.
fn new_document_by_field(version: DxfVersion, case: &Case) -> CadDocument {
    let mut document = new_document(version, &[Case { holds: Vec::new(), ..case.clone() }]);
    let layer = document.layers.get(&layer_name(0)).unwrap().handle;
    let mut record = ExtendedDataRecord::new(APP);
    record.values = case.holds.clone();
    document.object_xdata.entry(layer).or_default().upsert_record(record);
    document
}

/// The save of a record set through the function is refused by name.
fn assert_refused(document: &CadDocument, reason: &str) {
    let layer = document.layers.get(&layer_name(0)).unwrap().handle;
    let error = DwgWriter::write_to_vec(document).unwrap_err().to_string();
    for part in [layer.to_string().as_str(), APP, reason] {
        assert!(error.contains(part), "{part}: {error}");
    }
}

fn bit(data: &[u8], index: usize) -> bool {
    data[index / 8] & (0x80 >> (index % 8)) != 0
}

/// An application's handle as a record refers to it, and the data behind it.
fn handle_and_data(app: u64, data: &[u8]) -> Vec<u8> {
    let bytes: Vec<u8> = app.to_be_bytes().into_iter().skip_while(|&b| b == 0).collect();
    let mut out = vec![0x50 | bytes.len() as u8];
    out.extend(bytes);
    out.extend(data);
    out
}

/// Exchanges stretches of an object's record for others of the same length
/// and sets the record's checksum right.
fn exchange(section: &mut [u8], version: DxfVersion, offset: usize, pairs: &[(Vec<u8>, Vec<u8>)]) {
    let size = u16::from_le_bytes([section[offset], section[offset + 1]]);
    assert!(size < 0x8000, "size in one word");
    let mut begin = offset + 2;
    if version >= AC1024 {
        while section[begin] & 0x80 != 0 {
            begin += 1;
        }
        begin += 1;
    }
    let end = begin + usize::from(size);
    let checksum = |section: &[u8]| crc16(CRC16_SEED, &section[offset..end]).to_le_bytes();
    assert_eq!(section[end..end + 2], checksum(section), "checksum before the exchange");

    let places: Vec<usize> = pairs
        .iter()
        .map(|(old, new)| {
            assert_eq!(old.len(), new.len(), "an exchange keeps the length");
            let mut found = (begin * 8..=end * 8 - old.len() * 8)
                .filter(|&at| (0..old.len() * 8).all(|i| bit(section, at + i) == bit(old, i)));
            let place = found.next().expect("stretch to exchange");
            assert!(found.next().is_none(), "the stretch stands once in the record");
            place
        })
        .collect();
    for (&place, (_, new)) in places.iter().zip(pairs) {
        for i in 0..new.len() * 8 {
            let at = place + i;
            let mask = 0x80 >> (at % 8);
            section[at / 8] = if bit(new, i) { section[at / 8] | mask } else { section[at / 8] & !mask };
        }
    }
    let checksum = checksum(section);
    section[end..end + 2].copy_from_slice(&checksum);
}

/// The file with another section of objects of the same length: in place where
/// the format stores it plainly, in a container made anew where it packs it.
fn with_objects(file: &[u8], version: DxfVersion, objects: &[u8]) -> Vec<u8> {
    let (mut reader, info) = open(file);
    if version < AC1018 {
        let base = info.objects_base_offset as usize;
        let mut out = file.to_vec();
        out[base..base + objects.len()].copy_from_slice(objects);
        return out;
    }
    let sections: Vec<_> = info
        .section_descriptors
        .iter()
        .map(|entry| {
            let data = if entry.name == OBJECTS {
                assert_eq!(entry.compressed_size, objects.len() as u64);
                objects.to_vec()
            } else if entry.pages.is_empty() {
                // A section of zeros has no page.
                vec![0; entry.compressed_size as usize]
            } else {
                reader.get_section_buffer(&entry.name, &info).unwrap()
            };
            (entry, data)
        })
        .collect();
    let mut out = Cursor::new(Vec::new());
    if version == AC1021 {
        let mut writer = DwgFileHeaderWriterAC21::new(version, &mut out).unwrap();
        for (entry, data) in &sections {
            writer.add_section(&mut out, &entry.name, data).unwrap();
        }
        writer.write_file(&mut out).unwrap();
    } else {
        let mut writer =
            DwgFileHeaderWriterAC18::new(version, info.acad_maintenance_version, &mut out).unwrap();
        writer.set_code_page(info.code_page);
        for (entry, data) in &sections {
            let page = entry.decompressed_size as usize;
            writer.add_section(&mut out, &entry.name, data, entry.encoding == 2, page).unwrap();
        }
        writer.write_file(&mut out).unwrap();
    }
    out.into_inner()
}

/// A file whose layers hold exactly these applications with these bytes.
///
/// The library writes the file with other applications in their place, which
/// hold fillers of the same length; then the records are changed. So nothing
/// here rests on what the library writes for a layer's transparency. The
/// application's name is spelled as given.
fn source_file(version: DxfVersion, app_name: &'static str, layers: &[SourceLayer]) -> Vec<u8> {
    let mut seed = CadDocument::with_version(version);
    add_referred_layer(&mut seed);
    // Handles given one after the other, so that all take the same length.
    for app in [APP, DESCRIPTION] {
        seed.app_ids.remove(app).unwrap();
    }
    for app in [app_name, DESCRIPTION, ZEBRA, AARDVARK] {
        register(&mut seed, app);
    }
    let fillers = ["FILLER0", "FILLER1", "FILLER2", "FILLER3"];
    for app in fillers {
        register(&mut seed, app);
    }
    let app_handle = |seed: &CadDocument, app: &str| seed.app_ids.get(app).unwrap().handle.value();
    let mut exchanges = Vec::new();
    for (index, (name, blocks)) in layers.iter().enumerate() {
        let handle = add_layer(&mut seed, name);
        let mut pairs = Vec::new();
        for (place, (app, data)) in blocks.iter().enumerate() {
            // Pieces of at most 255 bytes, each behind its code and its length.
            let (mut old, mut values) = (Vec::with_capacity(data.len()), Vec::new());
            while old.len() < data.len() {
                let left = data.len() - old.len();
                // No rest that is too short for a piece of its own.
                let size = if (258..=259).contains(&left) { 255 } else { left.min(257) };
                let mut piece = vec![0xA5; size - 2];
                if old.is_empty() {
                    piece[0] = index as u8;
                }
                old.extend([4, piece.len() as u8]);
                old.extend_from_slice(&piece);
                values.push(XDataValue::BinaryData(piece));
            }
            attach(&mut seed, handle, fillers[place], values);
            pairs.push((
                handle_and_data(app_handle(&seed, fillers[place]), &old),
                handle_and_data(app_handle(&seed, app), data),
            ));
        }
        exchanges.push(pairs);
    }

    let file = write(&seed);
    let records = layer_records(&file, version);
    let (mut reader, info) = open(&file);
    let mut section = reader.get_section_buffer(OBJECTS, &info).unwrap();
    for ((name, _), pairs) in layers.iter().zip(&exchanges) {
        exchange(&mut section, version, record(&records, name).offset, pairs);
    }
    let file = with_objects(&file, version, &section);

    let records = layer_records(&file, version);
    assert_eq!(record(&records, REFERRED).handle, REFERRED_HANDLE);
    for (name, blocks) in layers {
        let expected: Vec<_> = blocks.iter().map(|(app, data)| (*app, data.as_slice())).collect();
        assert_eq!(record(&records, name).applications(), expected, "{version:?} source, {name}");
    }
    file
}

/// The document read from such a file, one layer for each case.
fn read_source(version: DxfVersion, app_name: &'static str, cases: &[Case]) -> CadDocument {
    let layers: Vec<SourceLayer> = cases
        .iter()
        .enumerate()
        .map(|(index, case)| {
            let data = stored(version, &case.holds);
            let blocks = if data.is_empty() { vec![] } else { vec![(app_name, data)] };
            (layer_name(index), blocks)
        })
        .collect();
    let document = read(&source_file(version, app_name, &layers));
    assert_eq!(document.version, version);
    for (index, case) in cases.iter().enumerate() {
        assert_layer(&document, &layer_name(index), case.reads_as, &case.holds, "source");
    }
    document
}

/// What a document says of a layer: its transparency, and the items as the file has them.
fn assert_layer(
    document: &CadDocument,
    name: &str,
    transparency: Transparency,
    items: &[XDataValue],
    stage: &str,
) {
    let layer = document.layers.get(name).unwrap_or_else(|| panic!("{stage}: no layer {name}"));
    assert_eq!(layer.transparency, transparency, "{stage}: transparency of {name}, {items:?}");
    let held = document.object_xdata(layer.handle).and_then(|data| data.get_record(APP));
    assert_eq!(
        held.map_or(&[][..], |record| record.values.as_slice()),
        items,
        "{stage}: items the document holds for {name}"
    );
}

// ── The checks ──────────────────────────────────────────────────────────────

/// The first of the faults, as many as a reader takes in.
fn first_of(faults: &[String]) -> String {
    const SHOWN: usize = 16;
    let shown = faults[..faults.len().min(SHOWN)].join("\n");
    match faults.len().saturating_sub(SHOWN) {
        0 => shown,
        more => format!("{shown}\nand {more} more"),
    }
}

/// Collects what the written files hold, and fails on their bytes before
/// anything is read through a document again.
#[derive(Default)]
struct Written {
    files: Vec<(String, Vec<u8>)>,
    compared: usize,
    faults: Vec<String>,
}

impl Written {
    fn add(&mut self, label: String, document: &CadDocument, cases: &[Case]) {
        let file = write(document);
        let records = layer_records(&file, document.version);
        if cases.iter().any(|case| case.holds.contains(&reference_to_a_layer())) {
            assert_eq!(record(&records, REFERRED).handle, REFERRED_HANDLE, "{label}");
        }
        for (index, case) in cases.iter().enumerate() {
            let name = layer_name(index);
            let data = stored(document.version, &case.writes);
            let expected: Vec<&[u8]> = if data.is_empty() { vec![] } else { vec![data.as_slice()] };
            self.compare(&format!("{label} {name}"), &record(&records, &name).transparency_data(), &expected);
        }
        self.files.push((label, file));
    }

    fn compare(&mut self, label: &str, actual: &[&[u8]], expected: &[&[u8]]) {
        self.compared += 1;
        if actual != expected {
            let list = |data: &[&[u8]]| data.iter().map(|d| shown(d)).collect::<Vec<_>>().join(" and ");
            self.faults.push(format!(
                "{label}: the file holds [{}], expected [{}]",
                list(actual),
                list(expected)
            ));
        }
    }

    fn assert_bytes(&self) {
        assert!(self.compared > 0);
        assert!(
            self.faults.is_empty(),
            "the number in the written file's bytes: {} of {} layers differ\n{}",
            self.faults.len(),
            self.compared,
            first_of(&self.faults)
        );
    }

    fn assert_all(&self, cases: &[Case]) {
        self.assert_bytes();
        for (label, file) in &self.files {
            let document = read(file);
            for (index, case) in cases.iter().enumerate() {
                assert_layer(&document, &layer_name(index), case.reads_back_as(), &case.writes, label);
            }
        }
    }
}

fn check_new(cases: &[Case]) {
    let mut written = Written::default();
    for version in VERSIONS {
        written.add(format!("new {version:?}"), &new_document(version, cases), cases);
    }
    written.assert_all(cases);
}

#[derive(Clone, Copy, PartialEq)]
enum Holds {
    /// The items, and the bytes they were read from.
    Items,
    /// The bytes as they were read, and no items.
    BytesAlone,
}

fn check_read_to(cases: &[Case], holds: Holds, targets: impl Fn(DxfVersion, DxfVersion) -> bool) {
    let mut written = Written::default();
    for from in VERSIONS {
        let mut document = read_source(from, APP, cases);
        if holds == Holds::BytesAlone {
            document.object_xdata.clear();
        }
        for (index, case) in cases.iter().enumerate() {
            if let Some(set) = case.set {
                set_transparency(&mut document, &layer_name(index), set);
            }
        }
        for to in VERSIONS.into_iter().filter(|&to| targets(from, to)) {
            document.version = to;
            written.add(format!("{from:?} to {to:?}"), &document, cases);
        }
    }
    written.assert_all(cases);
}

fn same_format(from: DxfVersion, to: DxfVersion) -> bool {
    from == to
}

fn another_format(from: DxfVersion, to: DxfVersion) -> bool {
    from != to
}

fn check_read(cases: &[Case]) {
    check_read_to(cases, Holds::Items, same_format);
}

// ── The classes of numbers, on a layer nobody changed ───────────────────────

#[test]
fn a_new_layer_keeps_zero() {
    check_new(&kept(ZERO));
}

#[test]
fn a_read_layer_keeps_zero() {
    check_read(&kept(ZERO));
}

#[test]
fn a_new_layer_keeps_a_number_that_says_its_amount_outright() {
    check_new(&kept(OUTRIGHT));
}

#[test]
fn a_read_layer_keeps_a_number_that_says_its_amount_outright() {
    check_read(&kept(OUTRIGHT));
}

#[test]
fn a_new_layer_keeps_a_number_with_highest_byte_3() {
    check_new(&kept(HIGHEST_BYTE_3));
}

#[test]
fn a_read_layer_keeps_a_number_with_highest_byte_3() {
    check_read(&kept(HIGHEST_BYTE_3));
}

#[test]
fn a_new_layer_keeps_a_number_for_by_block() {
    check_new(&kept(FOR_BY_BLOCK));
}

#[test]
fn a_read_layer_keeps_a_number_for_by_block() {
    check_read(&kept(FOR_BY_BLOCK));
}

#[test]
fn a_new_layer_keeps_a_number_the_library_does_not_decode() {
    check_new(&kept(NOT_DECODED));
}

#[test]
fn a_read_layer_keeps_a_number_the_library_does_not_decode() {
    check_read(&kept(NOT_DECODED));
}

#[test]
fn a_layer_read_in_one_format_keeps_its_number_in_every_other() {
    check_read_to(&kept(&other_numbers()), Holds::Items, another_format);
}

#[test]
fn a_number_held_only_as_read_bytes_is_kept_in_every_format() {
    check_read_to(&kept(&other_numbers()), Holds::BytesAlone, |_, _| true);
}

#[test]
fn a_number_survives_a_second_write_and_read() {
    let cases = kept(&other_numbers());
    let mut written = Written::default();
    for version in VERSIONS {
        let first = read(&write(&new_document(version, &cases)));
        let second = read(&write(&first));
        written.add(format!("third write in {version:?}"), &second, &cases);
    }
    written.assert_all(&cases);
}

/// Control: the number is already the library's own.
#[test]
fn control_the_librarys_own_numbers_come_back() {
    let cases = kept(LIBRARYS_OWN);
    check_new(&cases);
    check_read_to(&cases, Holds::Items, |_, _| true);
    check_read_to(&cases, Holds::BytesAlone, |_, _| true);
}

/// Control: the public decoding gives nothing for a number it does not know.
#[test]
fn control_the_public_decoding_knows_only_its_numbers() {
    for (n, _) in NOT_DECODED {
        assert_eq!(Transparency::from_layer_alpha_value(*n), None, "{n:#010X}");
    }
    for (n, says) in [ZERO, OUTRIGHT, HIGHEST_BYTE_3, FOR_BY_BLOCK, LIBRARYS_OWN].concat() {
        assert_eq!(Transparency::from_layer_alpha_value(n), Some(says), "{n:#010X}");
    }
}

// ── A transparency set by a caller ──────────────────────────────────────────

/// Control: every number gives way to the library's own for another transparency.
#[test]
fn control_a_new_layer_with_another_transparency_gets_the_librarys_number() {
    check_new(&changed_numbers());
}

/// Control.
#[test]
fn control_a_read_layer_with_another_transparency_gets_the_librarys_number() {
    check_read(&changed_numbers());
}

/// Control.
#[test]
fn control_a_transparency_set_after_a_read_is_written_in_every_other_format() {
    check_read_to(&changed_numbers(), Holds::Items, another_format);
}

/// Control.
#[test]
fn control_a_transparency_set_over_data_held_only_as_read_bytes_is_written() {
    check_read_to(&changed_numbers(), Holds::BytesAlone, |_, _| true);
}

/// Control: no item is made for an opaque layer, and the library's number for
/// any other. Zero is written for a layer that is "by layer", and read as opaque.
#[test]
fn control_a_layer_without_an_item_gets_one_only_for_a_set_transparency() {
    let mut cases = vec![Case::kept(vec![], OPAQUE)];
    cases.extend([T_32, CLEAR, BY_BLOCK, BY_LAYER].map(|set| Case::headed(vec![], set)));
    check_new(&cases);
    check_read_to(&cases, Holds::Items, |_, _| true);

    // Layers made in a drawing that was read, whose own layer has an item.
    let mut written = Written::default();
    for version in VERSIONS {
        let mut document = drawing_with_one_layer(version);
        add_cases(&mut document, &cases);
        written.add(format!("made in a read {version:?}"), &document, &cases);
    }
    written.assert_all(&cases);
}

fn drawing_with_one_layer(version: DxfVersion) -> CadDocument {
    let data = stored(version, &[number(own(T_32))]);
    read(&source_file(version, APP, &[("ALREADY".into(), vec![(APP, data)])]))
}

#[test]
fn a_layer_made_in_a_read_drawing_keeps_the_number_it_was_given() {
    let cases = kept(&other_numbers());
    let mut written = Written::default();
    for version in VERSIONS {
        let mut document = drawing_with_one_layer(version);
        add_cases(&mut document, &cases);
        written.add(format!("made in a read {version:?}"), &document, &cases);
    }
    written.assert_all(&cases);
}

/// The number is the one the layer's data holds at the write.
#[test]
fn a_number_a_caller_puts_in_place_of_the_read_one_is_kept() {
    let source = kept(&[(own(T_32), T_32), (0, OPAQUE), (own(T_33), T_33), (0x0300_00DF, T_32)]);
    let after = kept(&[
        (0x0300_00DF, T_32),
        (0x0400_00DF, OPAQUE),
        (0x0312_34DE, T_33),
        // Here the caller changes the layer's transparency as well.
        (0x0100_00DF, BY_BLOCK),
    ]);
    let mut written = Written::default();
    for version in VERSIONS {
        let mut document = read_source(version, APP, &source);
        for (index, case) in after.iter().enumerate() {
            let name = layer_name(index);
            let handle = document.layers.get(&name).unwrap().handle;
            attach(&mut document, handle, APP, case.holds.clone());
            set_transparency(&mut document, &name, case.reads_as);
        }
        written.add(format!("{version:?} with another number"), &document, &after);
    }
    written.assert_all(&after);
}

/// Changes a layer's items as a caller may through the document's public field.
/// The bytes that were read stay beside the changed items.
fn change_through_the_field(document: &mut CadDocument, layer: &str, items: &[XDataValue]) {
    let handle = document.layers.get(layer).unwrap().handle;
    let mut changed = ExtendedDataRecord::new(APP);
    changed.values = items.to_vec();
    document.object_xdata.get_mut(&handle).expect("items that were read").upsert_record(changed);
}

fn check_changed_through_the_field(source: &[Case], after: &[Case]) {
    assert_eq!(source.len(), after.len());
    let mut written = Written::default();
    for from in VERSIONS {
        let mut document = read_source(from, APP, source);
        for (index, case) in after.iter().enumerate() {
            let name = layer_name(index);
            change_through_the_field(&mut document, &name, &case.holds);
            if let Some(set) = case.set {
                set_transparency(&mut document, &name, set);
            }
            assert_layer(&document, &name, case.set.unwrap_or(case.reads_as), &case.holds, "changed");
        }
        for to in VERSIONS {
            document.version = to;
            written.add(format!("{from:?} to {to:?}, by the field"), &document, after);
        }
    }
    written.assert_all(after);
}

/// The items the document holds are written, and not the bytes that were read.
#[test]
fn a_number_a_caller_changes_through_the_public_field_is_kept() {
    let source = [
        kept(&[(0x0300_00DF, T_32), (own(T_32), T_32), (0, OPAQUE), (0x0400_00DF, OPAQUE), (0x0100_0000, BY_BLOCK)]),
        vec![
            Case::kept(with_items_behind(0x0300_00DF), T_32),
            Case::kept(vec![number(0)], OPAQUE),
            Case::kept(vec![text("read"), number(0x0300_00DF)], OPAQUE),
        ],
    ]
    .concat();
    let after = [
        kept(&[(0x0212_34DF, T_32), (0x0300_00DF, T_32), (0x0500_00DF, OPAQUE), (0, OPAQUE), (0x01FF_FFFF, BY_BLOCK)]),
        vec![
            Case::kept(vec![number(0x0212_34DF), text("changed"), reference_to_a_layer()], T_32),
            Case::kept(vec![text("changed"), number(0x0300_00DF)], OPAQUE),
            Case::kept(vec![number(0x0300_00FF), text("changed")], OPAQUE),
        ],
    ]
    .concat();
    check_changed_through_the_field(&source, &after);
}

/// Control: a transparency set beside such a change is written, and the
/// changed items behind it.
#[test]
fn control_a_transparency_set_beside_a_change_through_the_public_field_is_written() {
    let source = kept(&[(0x0300_00DF, T_32), (0, OPAQUE), (0x0400_00DF, OPAQUE)]);
    let after = [
        Case::changed(vec![number(0x0212_34DF), text("changed")], T_32, T_33),
        Case::changed(with_items_behind(0x0400_00DF), OPAQUE, T_32),
        Case::changed(vec![number(0)], OPAQUE, BY_BLOCK),
    ];
    check_changed_through_the_field(&source, &after);
}

/// Control: a layer whose item a caller took away has none if it is opaque,
/// and else the library's number.
#[test]
fn control_an_item_a_caller_removes_is_made_anew_only_for_a_transparency() {
    let source = kept(&[(0, OPAQUE), (0x0400_00DF, OPAQUE), (0x0300_00DF, T_32), (0x0100_00DF, BY_BLOCK)]);
    let after = [
        Case::kept(vec![], OPAQUE),
        Case::kept(vec![], OPAQUE),
        Case::headed(vec![], T_32),
        Case::headed(vec![], BY_BLOCK),
    ];
    let mut written = Written::default();
    for version in VERSIONS {
        let mut document = read_source(version, APP, &source);
        for index in 0..source.len() {
            let handle = document.layers.get(&layer_name(index)).unwrap().handle;
            assert!(document.remove_object_xdata_record(handle, APP));
        }
        written.add(format!("{version:?} without the item"), &document, &after);
    }
    written.assert_all(&after);
}

// ── Other items under the application ───────────────────────────────────────

fn kept_with_items_behind() -> Vec<Case> {
    other_numbers().into_iter().map(|(n, says)| Case::kept(with_items_behind(n), says)).collect()
}

#[test]
fn a_new_layer_keeps_its_number_and_the_items_behind_it() {
    check_new(&kept_with_items_behind());
}

#[test]
fn a_read_layer_keeps_its_number_and_the_items_behind_it() {
    check_read_to(&kept_with_items_behind(), Holds::Items, |_, _| true);
}

/// Also between formats that store text differently.
#[test]
fn a_number_held_only_as_read_bytes_is_kept_with_the_items_behind_it() {
    check_read_to(&kept_with_items_behind(), Holds::BytesAlone, |_, _| true);
}

/// Control: only the leading number changes.
#[test]
fn control_items_behind_a_changed_number_stay() {
    let cases = changed_with_items_behind();
    check_new(&cases);
    check_read_to(&cases, Holds::Items, |_, _| true);
}

/// Control.
#[test]
fn control_items_behind_a_changed_number_stay_where_only_read_bytes_are_held() {
    check_read_to(&changed_with_items_behind(), Holds::BytesAlone, |_, _| true);
}

fn changed_with_items_behind() -> Vec<Case> {
    let mut cases = Vec::new();
    for (n, says) in [other_numbers(), LIBRARYS_OWN.to_vec()].concat() {
        // The amount of the second number, and one that stands nowhere.
        for set in [Transparency::Explicit(51), Transparency::Explicit(90)] {
            cases.push(Case::changed(with_items_behind(n), says, set));
        }
    }
    for (n, says) in LIBRARYS_OWN {
        cases.push(Case::kept(with_items_behind(*n), *says));
    }
    cases
}

#[test]
fn a_new_layers_number_behind_another_item_is_not_touched() {
    check_new(&untouched(led_by_another_item()));
}

#[test]
fn a_read_layers_number_behind_another_item_is_not_touched() {
    check_read_to(&untouched(led_by_another_item()), Holds::Items, |_, _| true);
}

/// Also between formats that store text differently, where bytes alone cannot
/// be taken over: the items are.
#[test]
fn a_number_behind_another_item_held_only_as_read_bytes_is_not_touched() {
    check_read_to(&untouched(led_by_another_item()), Holds::BytesAlone, |_, _| true);
}

#[test]
fn a_transparency_set_on_a_new_layer_goes_before_data_without_a_leading_number() {
    check_new(&headed(led_by_another_item()));
}

#[test]
fn a_transparency_set_on_a_read_layer_goes_before_data_without_a_leading_number() {
    let cases = headed(led_by_another_item());
    check_read_to(&cases, Holds::Items, |_, _| true);
    check_read_to(&cases, Holds::BytesAlone, |_, _| true);
}

#[test]
fn a_transparency_set_on_a_new_layer_goes_before_data_without_any_number() {
    check_new(&headed(without_a_number()));
}

#[test]
fn a_transparency_set_on_a_read_layer_goes_before_data_without_any_number() {
    let cases = headed(without_a_number());
    check_read_to(&cases, Holds::Items, |_, _| true);
    check_read_to(&cases, Holds::BytesAlone, |_, _| true);
}

/// Control.
#[test]
fn control_data_without_any_number_stays_on_an_opaque_layer() {
    let cases = untouched(without_a_number());
    check_new(&cases);
    check_read_to(&cases, Holds::Items, |_, _| true);
}

/// An item of a kind the library does not know.
const UNKNOWN_ITEM: [u8; 4] = [99, 1, 2, 3];

fn before_unknown(version: DxfVersion, items: &[XDataValue]) -> Vec<u8> {
    [stored(version, items), UNKNOWN_ITEM.to_vec()].concat()
}

fn same_text_storage(from: DxfVersion, to: DxfVersion) -> bool {
    (from < AC1021) == (to < AC1021)
}

/// Layers whose items stand before one the library does not know. The document
/// then holds the data only as it was read, and the reader takes the
/// transparency from the leading number all the same.
///
/// The whole data is compared. Where both formats store text alike, the bytes
/// of the unknown kind are at its end. Where they do not, those bytes cannot
/// be taken over, since text may be among them: there the items before them
/// are the whole data, stored as the written format stores them.
fn check_before_unknown(cases: &[Case], targets: impl Fn(DxfVersion, DxfVersion) -> bool) {
    let mut written = Written::default();
    let mut in_the_format_read = Vec::new();
    for from in VERSIONS {
        let layers: Vec<SourceLayer> = cases
            .iter()
            .enumerate()
            .map(|(index, case)| (layer_name(index), vec![(APP, before_unknown(from, &case.holds))]))
            .collect();
        let mut document = read(&source_file(from, APP, &layers));
        for (index, case) in cases.iter().enumerate() {
            let name = layer_name(index);
            assert_layer(&document, &name, case.reads_as, &[], "bytes that are no items");
            if let Some(set) = case.set {
                set_transparency(&mut document, &name, set);
            }
        }
        for to in VERSIONS.into_iter().filter(|&to| targets(from, to)) {
            document.version = to;
            let label = format!("{from:?} to {to:?}");
            let file = write(&document);
            let records = layer_records(&file, to);
            for (index, case) in cases.iter().enumerate() {
                let name = layer_name(index);
                let label = format!("{label} {name}");
                let layer = record(&records, &name);
                let actual = layer.transparency_data();
                if same_text_storage(from, to) {
                    written.compare(&label, &actual, &[before_unknown(to, &case.writes).as_slice()]);
                } else {
                    let known = stored(to, &case.writes);
                    assert!(!known.windows(UNKNOWN_ITEM.len()).any(|bytes| bytes == UNKNOWN_ITEM));
                    written.compare(&label, &actual, &[known.as_slice()]);
                }
            }
            written.files.push((label, file));
            in_the_format_read.push(from == to);
        }
    }
    written.assert_bytes();
    for ((label, file), in_the_format_read) in written.files.iter().zip(in_the_format_read) {
        let document = read(file);
        for (index, case) in cases.iter().enumerate() {
            let layer = document.layers.get(&layer_name(index)).unwrap();
            assert_eq!(layer.transparency, case.reads_back_as(), "{label}: transparency of {}", layer.name);
            if in_the_format_read {
                assert_layer(&document, &layer.name, case.reads_back_as(), &[], label);
            }
        }
    }
}

fn every_number() -> Vec<(u32, Transparency)> {
    [other_numbers(), LIBRARYS_OWN.to_vec()].concat()
}

#[test]
fn a_number_before_an_item_the_library_does_not_know_is_kept() {
    check_before_unknown(&kept(&every_number()), same_format);
}

#[test]
fn a_number_before_an_item_the_library_does_not_know_is_kept_in_every_other_format() {
    check_before_unknown(&kept(&every_number()), another_format);
}

/// In every format: only the leading number gives way, and where none leads,
/// the library's own goes before all that was there.
#[test]
fn a_transparency_set_before_an_item_the_library_does_not_know_leaves_what_is_behind() {
    let mut cases = changed_numbers();
    cases.extend(headed(vec![vec![XDataValue::Integer16(223)], vec![handle_item(), number(0x0300_00DF)]]));
    check_before_unknown(&cases, |_, _| true);
}

/// Where text is stored differently, the items the library knows come back in
/// their order, a second number and a text among them, and the item it does
/// not know is not taken over.
#[test]
fn items_before_an_item_the_library_does_not_know_are_kept_where_text_is_stored_differently() {
    let led = vec![number(0x0300_00DF), number(0x1234_5678), text("known")];
    let mut cases = vec![Case::kept(led.clone(), T_32), Case::kept(with_items_behind(0x0400_00DF), OPAQUE)];
    cases.extend([OPAQUE, T_33, BY_BLOCK].map(|set| Case::changed(led.clone(), T_32, set)));
    let not_led = vec![vec![text("known"), number(0x0300_00DF)], vec![text("known"), reference_to_a_layer()]];
    cases.extend(untouched(not_led.clone()));
    cases.extend(headed(not_led));
    check_before_unknown(&cases, |from, to| !same_text_storage(from, to));
}

/// Control: over such data, too, a transparency that a caller sets is written.
/// This looks at the leading number alone, in every format.
#[test]
fn control_a_transparency_set_before_an_item_the_library_does_not_know_is_written() {
    let numbers = every_number();
    for from in VERSIONS {
        let layers: Vec<SourceLayer> = numbers
            .iter()
            .enumerate()
            .map(|(index, &(n, _))| (layer_name(index), vec![(APP, before_unknown(from, &[number(n)]))]))
            .collect();
        let mut document = read(&source_file(from, APP, &layers));
        for set in [T_33, Transparency::Explicit(90), BY_BLOCK] {
            for index in 0..numbers.len() {
                set_transparency(&mut document, &layer_name(index), set);
            }
            for to in VERSIONS {
                document.version = to;
                let records = layer_records(&write(&document), to);
                for (index, &(n, says)) in numbers.iter().enumerate().filter(|(_, (_, says))| *says != set) {
                    let layer = record(&records, &layer_name(index));
                    let data = layer.transparency_data();
                    let case = format!("{from:?} to {to:?}, {n:#010X}, {says:?} set to {set:?}");
                    assert_eq!(data.len(), 1, "{case}");
                    assert!(
                        data[0].starts_with(&stored(to, &[number(own(set))])),
                        "{case}: the file holds {}",
                        shown(data[0])
                    );
                }
            }
        }
    }
}

// ── The other applications of the layer ─────────────────────────────────────

/// Control: on a layer of a document made from nothing the application stands
/// behind the others and before the layer's description, wherever it was put.
/// This looks at the order alone.
#[test]
fn control_a_new_layers_transparency_stands_before_its_description() {
    let mut cases = kept(&other_numbers());
    cases.extend(kept(LIBRARYS_OWN));
    cases.extend(changed_numbers());
    cases.extend(untouched(led_by_another_item()));
    cases.extend(headed(led_by_another_item()));
    cases.extend(headed(without_a_number()));
    for version in VERSIONS {
        let mut document = new_document(version, &[]);
        register(&mut document, ZEBRA);
        register(&mut document, AARDVARK);
        for (index, case) in cases.iter().enumerate() {
            let name = layer_name(index);
            let handle = add_layer(&mut document, &name);
            attach(&mut document, handle, APP, case.holds.clone());
            attach(&mut document, handle, ZEBRA, vec![XDataValue::Integer16(31)]);
            attach(&mut document, handle, AARDVARK, vec![XDataValue::Integer16(17)]);
            let layer = document.layers.get_mut(&name).unwrap();
            layer.transparency = case.set.unwrap_or(case.reads_as);
            layer.description = "described".into();
        }
        let records = layer_records(&write(&document), version);
        for index in 0..cases.len() {
            let layer = record(&records, &layer_name(index));
            let order: Vec<&str> = layer.applications().iter().map(|(app, _)| *app).collect();
            assert_eq!(order, [ZEBRA, AARDVARK, APP, DESCRIPTION], "{version:?}: {}", layer.name);
        }
    }
}

/// Layers that were read, with the application at each place among others.
fn check_places(cases: &[Case]) {
    let orders = [
        [ZEBRA, APP, AARDVARK, DESCRIPTION],
        [APP, ZEBRA, DESCRIPTION, AARDVARK],
        [DESCRIPTION, AARDVARK, ZEBRA, APP],
    ];
    let blocks = |version, order: [&'static str; 4], items: &[XDataValue]| {
        order
            .map(|app| {
                let data = match app {
                    APP => stored(version, items),
                    DESCRIPTION => stored(version, &[text(""), text("described")]),
                    // A number under another application is no transparency.
                    ZEBRA => stored(version, &[number(0x0300_00AA)]),
                    _ => stored(version, &[XDataValue::Integer16(17)]),
                };
                (app, data)
            })
            .to_vec()
    };
    let mut faults = Vec::new();
    for version in VERSIONS {
        let mut layers: Vec<SourceLayer> = Vec::new();
        let mut expected = Vec::new();
        let mut set = Vec::new();
        for case in cases {
            for order in orders {
                let name = layer_name(layers.len());
                layers.push((name.clone(), blocks(version, order, &case.holds)));
                expected.push((name.clone(), blocks(version, order, &case.writes)));
                set.extend(case.set.map(|transparency| (name, transparency)));
            }
        }
        let mut document = read(&source_file(version, APP, &layers));
        for (name, transparency) in set {
            set_transparency(&mut document, &name, transparency);
        }
        let records = layer_records(&write(&document), version);
        for (name, blocks) in expected {
            let actual = record(&records, &name).applications();
            let list = |blocks: &[(&str, &[u8])]| {
                blocks.iter().map(|(app, data)| format!("{app}: {}", shown(data))).collect::<Vec<_>>().join("; ")
            };
            let blocks: Vec<_> = blocks.iter().map(|(app, data)| (*app, data.as_slice())).collect();
            if actual != blocks {
                faults.push(format!(
                    "{version:?} {name}: the file holds\n  {}\nexpected\n  {}",
                    list(&actual),
                    list(&blocks)
                ));
            }
        }
    }
    assert!(
        faults.is_empty(),
        "the numbers and places in the written file's bytes: {} layers differ\n{}",
        faults.len(),
        first_of(&faults)
    );
}

#[test]
fn a_kept_number_stays_at_its_place_among_the_applications_that_were_read() {
    check_places(&kept(&other_numbers()));
}

#[test]
fn data_without_a_leading_number_stays_at_its_place_among_the_applications_that_were_read() {
    let mut cases = untouched(led_by_another_item());
    cases.extend(headed(led_by_another_item()));
    cases.extend(headed(without_a_number()));
    check_places(&cases);
}

/// Control.
#[test]
fn control_a_changed_number_stays_at_its_place_among_the_applications_that_were_read() {
    let mut cases = changed_numbers();
    cases.truncate(40);
    cases.extend(kept(LIBRARYS_OWN));
    check_places(&cases);
}

// ── Other ways a layer comes by its number ──────────────────────────────────

/// Applications are the same whether their names are in capitals or not.
#[test]
fn a_number_under_the_application_named_in_capitals_is_kept() {
    const CAPITALS: &str = "ACCMTRANSPARENCY";
    let cases = kept(&other_numbers());
    let mut written = Written::default();
    for version in VERSIONS {
        let document = read_source(version, CAPITALS, &cases);
        written.add(format!("{version:?} in capitals"), &document, &cases);
    }
    written.assert_all(&cases);
}

/// A document read from DXF whose layers hold these numbers, each behind a
/// text if one is given. The DXF text is changed, since only what is read from
/// it matters here.
fn read_from_dxf(numbers: &[(u32, Transparency)], before: Option<&str>) -> CadDocument {
    let mut seed = CadDocument::with_version(AC1032);
    for index in 0..numbers.len() {
        let name = layer_name(index);
        add_layer(&mut seed, &name);
        set_transparency(&mut seed, &name, Transparency::Explicit(100 + index as u8));
    }
    let dxf = String::from_utf8(DxfWriter::new(&seed).write_to_vec().expect("write DXF")).unwrap();
    let mut lines: Vec<String> = dxf.lines().map(|line| line.trim().to_string()).collect();
    for (index, &(n, _)) in numbers.iter().enumerate() {
        let written = own(Transparency::Explicit(100 + index as u8)).to_string();
        let places: Vec<usize> = lines
            .windows(4)
            .enumerate()
            .filter(|(_, w)| w[0] == "1001" && w[1] == APP && w[2] == "1071" && w[3] == written)
            .map(|(at, _)| at + 3)
            .collect();
        assert_eq!(places.len(), 1, "the layer's number in the DXF text");
        lines[places[0]] = (n as i32).to_string();
        if let Some(before) = before {
            let at = places[0] - 1;
            lines.splice(at..at, ["1000".to_string(), before.to_string()]);
        }
    }
    DxfReader::from_reader(Cursor::new(lines.join("\n").into_bytes())).unwrap().read().expect("read DXF")
}

#[test]
fn a_number_read_from_dxf_is_kept_in_dwg() {
    let numbers = other_numbers();
    let cases = kept(&numbers);
    let mut document = read_from_dxf(&numbers, None);
    for (index, case) in cases.iter().enumerate() {
        assert_layer(&document, &layer_name(index), case.reads_as, &case.holds, "from DXF");
    }
    let mut written = Written::default();
    for version in VERSIONS {
        document.version = version;
        written.add(format!("DXF to {version:?}"), &document, &cases);
    }
    written.assert_all(&cases);
}

const BEHIND_TEXT_IN_DXF: &[(u32, Transparency)] =
    &[(0x0300_00DF, T_32), (0x0300_0000, CLEAR), (0x0100_00DF, BY_BLOCK), (0x0200_00DF, T_32)];
const OPAQUE_BEHIND_TEXT_IN_DXF: &[(u32, Transparency)] =
    &[(0x0300_00FF, OPAQUE), (0, OPAQUE), (0x0500_00DF, OPAQUE)];

/// Control: the DXF reader, unlike the DWG reader, takes a layer's
/// transparency also from a number behind another item.
#[test]
fn control_a_number_behind_a_text_in_dxf_is_the_layers_transparency() {
    for numbers in [BEHIND_TEXT_IN_DXF, OPAQUE_BEHIND_TEXT_IN_DXF] {
        let document = read_from_dxf(numbers, Some("first"));
        for (index, &(n, says)) in numbers.iter().enumerate() {
            assert_layer(&document, &layer_name(index), says, &[text("first"), number(n)], "from DXF");
        }
    }
}

fn check_behind_text_in_dxf(
    numbers: &[(u32, Transparency)],
    case: impl Fn(Vec<XDataValue>, Transparency) -> Case,
) {
    let mut document = read_from_dxf(numbers, Some("first"));
    let cases: Vec<Case> =
        numbers.iter().map(|&(n, says)| case(vec![text("first"), number(n)], says)).collect();
    let mut written = Written::default();
    for version in VERSIONS {
        document.version = version;
        written.add(format!("DXF to {version:?}"), &document, &cases);
    }
    written.assert_all(&cases);
}

/// In DWG only a leading number is a transparency: the library's own goes to
/// the head, and what was read stays behind it.
#[test]
fn a_transparency_read_from_a_number_behind_a_text_in_dxf_is_written_at_the_head() {
    check_behind_text_in_dxf(BEHIND_TEXT_IN_DXF, Case::headed);
}

/// An opaque layer needs no number at the head: its data comes back as it was.
#[test]
fn an_opaque_layers_number_behind_a_text_in_dxf_is_not_touched() {
    check_behind_text_in_dxf(OPAQUE_BEHIND_TEXT_IN_DXF, Case::kept);
}

// ── Entities, and the repository's drawings ─────────────────────────────────

/// Control: an entity's transparency is a field of its record, from AC1018 on,
/// and there zero is "by layer".
#[test]
fn control_an_entitys_transparency_is_written_as_a_field_of_its_record() {
    let values = [BY_LAYER, BY_BLOCK, OPAQUE, T_32, CLEAR];
    for version in VERSIONS.into_iter().filter(|&version| version >= AC1018) {
        let mut document = new_document(version, &kept(ZERO));
        let handles = values.map(|transparency| {
            let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
            line.common.layer = layer_name(0);
            line.common.transparency = transparency;
            document.add_entity(EntityType::Line(line)).unwrap()
        });
        let first = write(&document);
        let second = write(&read(&first));
        for (stage, file) in [("first write", first), ("second write", second)] {
            let (_, objects) = object_reader(&file);
            for (handle, transparency) in handles.iter().zip(values) {
                let offset = objects.offset_for(handle.value()).expect("line") as usize;
                let (kind, mut bits) = objects.read_record_at(offset).unwrap();
                assert_eq!(kind, OBJ_LINE);
                let common = objects.read_common_entity_data(&mut bits, kind);
                assert!(common.common.eed_raw.is_empty(), "{version:?} {stage}: extended data");
                assert_eq!(common.transparency, transparency, "{version:?} {stage}");
            }
        }
    }
}

/// The drawings of this repository from AC1012 on.
const DRAWINGS: [&str; 37] = [
    "anonymous-names.dwg",
    "datatable/point_object_id.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-2004.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-2007.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-2018.dwg",
    "fixtures/annotative-mtext-columns/annotative-columns-single-2007.dwg",
    "fixtures/associative/dimassoc-perpendicular.dwg",
    "fixtures/associative/r2010-v2-inline-group.dwg",
    "fixtures/dynamic-blocks/constraints.dwg",
    "fixtures/dynamic-blocks/lookup.dwg",
    "fixtures/dynamic-blocks/point.dwg",
    "fixtures/dynamic-blocks/polar.dwg",
    "fixtures/dynamic-blocks/xy.dwg",
    "fixtures/issue1583/annotative-block-2007.dwg",
    "fixtures/issue1583/annotative-block-2013.dwg",
    "fixtures/issue1583/annotative-block-2018.dwg",
    "fixtures/issue1583/annotative-mixed-2007.dwg",
    "fixtures/issue1583/annotative-single-2007.dwg",
    "fixtures/issue1583/annotative_2007.dwg",
    "fixtures/issue177/annotative_2018.dwg",
    "fixtures/issue234/poly_self_intersection.dwg",
    "fixtures/legacy_escapes/ac1015_ansi_936_cif.dwg",
    "fixtures/legacy_escapes/ac1015_ansi_936_mif.dwg",
    "fixtures/legacy_escapes/ac1015_held_0.dwg",
    "fixtures/legacy_escapes/ac1015_held_1.dwg",
    "fixtures/legacy_escapes/ac1015_held_2.dwg",
    "fixtures/legacy_escapes/ac1015_not_held.dwg",
    "fixtures/legacy_escapes/ac1018_held_0.dwg",
    "fixtures/legacy_escapes/ac1018_held_1.dwg",
    "fixtures/legacy_escapes/ac1018_held_2.dwg",
    "fixtures/proxy_r13_r14/oda_r13.dwg",
    "fixtures/proxy_r13_r14/oda_r14.dwg",
    "fixtures/subentity-data/subentities-AC1015.dwg",
    "fixtures/subentity-data/subentities-AC1032.dwg",
    "fixtures/viewport-status-flags/viewport-status-flags.dwg",
    "mpolygon-fixture.dwg",
    "r2004_short_header_trailer.dwg",
];

/// Control: what the repository's drawings show, layer by layer: no layer's
/// number differs, and no layer without one is given one. In every drawing a
/// layer is compared. A layer that the written file has no longer is named in
/// the output, and is a mismatch if it had a number.
#[test]
fn control_the_repositorys_drawings_keep_their_layers_numbers() {
    let (mut compared, mut with_item) = (0, 0);
    let mut differ = Vec::new();
    for path in DRAWINGS {
        let file = std::fs::read(format!("tests/{path}")).unwrap();
        let version = read_version(&file);
        let source = layer_records(&file, version);
        let written = layer_records(&write(&read(&file)), version);
        println!("{path}, {version:?}: {} layers", source.len());
        let compared_before = compared;
        for layer in &source {
            let list = |data: &[&[u8]]| data.iter().map(|d| shown(d)).collect::<Vec<_>>().join(" and ");
            let before = layer.transparency_data();
            let Some(after) = written.iter().find(|other| other.name == layer.name) else {
                let line = format!("  {}: [{}] not in the written file", layer.name, list(&before));
                println!("{line}");
                if !before.is_empty() {
                    differ.push(format!("{path}{line}"));
                }
                continue;
            };
            let after = after.transparency_data();
            compared += 1;
            if before.is_empty() && after.is_empty() {
                continue;
            }
            with_item += 1;
            let line = format!("  {}: [{}] written [{}]", layer.name, list(&before), list(&after));
            println!("{line}");
            if before != after {
                differ.push(format!("{path}{line}"));
            }
        }
        assert!(compared > compared_before, "{path}: no layer to compare");
    }
    println!("{compared} layers compared, {with_item} of them with a number");
    assert!(differ.is_empty(), "layers' numbers differ:\n{}", differ.join("\n"));
}

fn read_version(file: &[u8]) -> DxfVersion {
    DxfVersion::from_version_string(std::str::from_utf8(&file[..6]).unwrap())
}

// ── What is written where the data is unusual ───────────────────────────────

fn read_layers(version: DxfVersion, data: &[Vec<(&'static str, Vec<u8>)>]) -> CadDocument {
    let layers: Vec<SourceLayer> =
        data.iter().enumerate().map(|(index, blocks)| (layer_name(index), blocks.clone())).collect();
    read(&source_file(version, APP, &layers))
}

/// The data a file holds for the first layer, and the transparency read from it.
fn written_first_layer(document: &CadDocument) -> (Vec<Vec<u8>>, CadDocument) {
    let file = write(document);
    let records = layer_records(&file, document.version);
    let data = record(&records, &layer_name(0)).transparency_data();
    (data.into_iter().map(<[u8]>::to_vec).collect(), read(&file))
}

fn transparency_of_first(document: &CadDocument) -> Transparency {
    document.layers.get(&layer_name(0)).unwrap().transparency
}

/// Items without a number, put beside bytes with an item the library does not
/// know, on an opaque layer: the bytes are written where they can be, and the
/// number at their head then says opaque. Elsewhere the items are written.
#[test]
fn a_layer_set_opaque_beside_items_put_over_an_item_the_library_does_not_know_is_opaque() {
    let items = [text("put")];
    for from in VERSIONS {
        let mut document = read_layers(from, &[vec![(APP, before_unknown(from, &[number(0x0300_00DF)]))]]);
        let handle = document.layers.get(&layer_name(0)).unwrap().handle;
        let mut put = ExtendedDataRecord::new(APP);
        put.values = items.to_vec();
        document.object_xdata.entry(handle).or_default().upsert_record(put);
        set_transparency(&mut document, &layer_name(0), OPAQUE);
        for to in VERSIONS {
            document.version = to;
            let (data, reopened) = written_first_layer(&document);
            let expected = if same_text_storage(from, to) {
                before_unknown(to, &[number(own(OPAQUE))])
            } else {
                stored(to, &items)
            };
            assert_eq!(data, [expected], "{from:?} to {to:?}");
            assert_eq!(transparency_of_first(&reopened), OPAQUE, "{from:?} to {to:?}");
        }
    }
}

/// Items with a number, or with a transparency to be put at their head, that a
/// caller puts over such bytes are written in place of them.
#[test]
fn items_put_over_an_item_the_library_does_not_know_are_written() {
    let after = [
        Case::kept(vec![number(0x0212_34DF), text("changed"), reference_to_a_layer()], T_32),
        Case::changed(vec![number(0x0300_00DF), text("changed")], T_32, T_33),
        Case::headed(vec![text("changed"), number(0x0300_00DF)], T_33),
    ];
    let mut written = Written::default();
    for from in VERSIONS {
        let read_data = vec![(APP, before_unknown(from, &[number(0x0300_00DF)]))];
        let mut document = read_layers(from, &[read_data.clone(), read_data.clone(), read_data]);
        for (index, case) in after.iter().enumerate() {
            let name = layer_name(index);
            let handle = document.layers.get(&name).unwrap().handle;
            let mut put = ExtendedDataRecord::new(APP);
            put.values = case.holds.clone();
            document.object_xdata.entry(handle).or_default().upsert_record(put);
            set_transparency(&mut document, &name, case.set.unwrap_or(case.reads_as));
        }
        for to in VERSIONS {
            document.version = to;
            written.add(format!("{from:?} to {to:?}"), &document, &after);
        }
    }
    written.assert_all(&after);
}

/// An empty binary item is an item: the number behind it does not come to lead.
#[test]
fn a_number_behind_an_empty_binary_item_does_not_come_to_lead() {
    let holds = vec![XDataValue::BinaryData(vec![]), number(0x0300_00DF)];
    let mut cases = untouched(vec![holds.clone()]);
    cases.extend(headed(vec![holds]));
    cases.push(Case::kept(vec![number(0x0300_00DF), XDataValue::BinaryData(vec![]), number(0)], T_32));
    check_new(&cases);
    check_read_to(&cases, Holds::Items, |_, _| true);
    check_read_to(&cases, Holds::BytesAlone, |_, _| true);
}

/// Nor does the number of a second stretch, where nothing of the first can be
/// taken over.
#[test]
fn a_number_of_a_second_stretch_does_not_come_to_lead() {
    for from in VERSIONS {
        let second = [number(0x0300_00DF), text("second")];
        let mut document =
            read_layers(from, &[vec![(APP, UNKNOWN_ITEM.to_vec()), (APP, stored(from, &second))]]);
        assert_eq!(transparency_of_first(&document), OPAQUE);
        for to in VERSIONS {
            document.version = to;
            let (data, reopened) = written_first_layer(&document);
            let expected = if same_text_storage(from, to) {
                vec![UNKNOWN_ITEM.to_vec(), stored(to, &second)]
            } else {
                vec![stored(to, &[&[number(own(OPAQUE))][..], &second].concat())]
            };
            assert_eq!(data, expected, "{from:?} to {to:?}");
            assert_eq!(transparency_of_first(&reopened), OPAQUE, "{from:?} to {to:?}");
        }
    }
}

/// Two stretches of data under the application, with another application
/// between them. The first one's number is the layer's.
#[test]
fn two_stretches_of_data_are_both_kept() {
    let second = [number(0x0200_00DF), text("second")];
    for from in VERSIONS {
        for is_unknown in [true, false] {
            let first = |version, n| {
                let items = [number(n), text("first")];
                if is_unknown && same_text_storage(from, version) {
                    before_unknown(version, &items)
                } else {
                    stored(version, &items)
                }
            };
            let zebra = |version| (ZEBRA, stored(version, &[number(0x0300_00AA)]));
            let blocks =
                vec![(APP, first(from, 0x0300_00DF)), zebra(from), (APP, stored(from, &second))];
            for bytes_alone in [false, true] {
                for (set, lead) in [(T_32, 0x0300_00DF), (T_33, own(T_33)), (OPAQUE, own(OPAQUE))] {
                    let mut document = read_layers(from, std::slice::from_ref(&blocks));
                    assert_eq!(transparency_of_first(&document), T_32);
                    set_transparency(&mut document, &layer_name(0), set);
                    if bytes_alone {
                        document.object_xdata.clear();
                    }
                    for to in VERSIONS {
                        document.version = to;
                        let label = format!("{from:?} to {to:?}, {is_unknown}, {bytes_alone}, {set:?}");
                        let (data, reopened) = written_first_layer(&document);
                        assert_eq!(data, [first(to, lead), stored(to, &second)], "{label}");
                        assert_eq!(transparency_of_first(&reopened), set, "{label}");
                        if from == to {
                            let records = layer_records(&write(&document), to);
                            let order: Vec<_> = record(&records, &layer_name(0))
                                .applications()
                                .iter()
                                .map(|(app, _)| app.to_string())
                                .collect();
                            assert_eq!(order, [APP, ZEBRA, APP], "{label}");
                        }
                    }
                }
            }
        }
    }
}

/// Forty letters in code page 1254, one byte each there. In the documents of
/// these tests, whose code page is 1252, each would take seven.
const LETTERS: usize = 40;

fn letters() -> XDataValue {
    text(&"\u{15F}".repeat(LETTERS))
}

fn letters_in_1254() -> Vec<u8> {
    let mut bytes = vec![0, LETTERS as u8, 0, 33];
    bytes.extend([0xFE; LETTERS]);
    bytes
}

/// The bytes behind the number are written as they were read where text is
/// stored alike, whatever code page they name.
#[test]
fn a_changed_number_leaves_a_text_of_another_code_page_behind_it() {
    let before_2007 = || VERSIONS.into_iter().filter(|&version| version < AC1021);
    for from in before_2007() {
        let data = |n| [stored(from, &[number(n)]), letters_in_1254(), vec![70, 7, 0]].concat();
        let mut document = read_layers(from, &[vec![(APP, data(0x0300_00DF))]]);
        for (set, lead) in [(T_32, 0x0300_00DF), (T_33, own(T_33)), (OPAQUE, own(OPAQUE))] {
            set_transparency(&mut document, &layer_name(0), set);
            for to in before_2007() {
                document.version = to;
                let (written, reopened) = written_first_layer(&document);
                assert_eq!(written, [data(lead)], "{from:?} to {to:?}, {set:?}");
                let items = [number(lead), letters(), XDataValue::Integer16(7)];
                assert_layer(&reopened, &layer_name(0), set, &items, "reopened");
            }
        }
    }
}

/// A save is refused for a text that is longer in the written format than its
/// length can say, however it came to stand there, and a text that fits is
/// written with what stands behind it.
#[test]
fn a_text_too_long_for_the_written_format_is_refused() {
    let behind = XDataValue::Integer16(7);
    let ascii = text(&"x".repeat(300));
    let fits = text(&"x".repeat(255));
    for to in VERSIONS {
        for (long, bytes) in [(letters(), 7 * LETTERS), (ascii.clone(), 300), (fits.clone(), 255)] {
            let holds = [number(0x0300_00DF), XDataValue::Integer16(5), long, behind.clone()];
            let case = Case::kept(holds.to_vec(), T_32);
            let mut document = new_document_by_field(to, &case);
            if bytes > 255 && to < AC1021 {
                assert_refused(&new_document(to, &[case]), "longer than the 255 bytes");
                assert_text_refused(&document, APP, bytes);
                set_transparency(&mut document, &layer_name(0), T_33);
                assert_text_refused(&document, APP, bytes);
                continue;
            }
            let (_, reopened) = written_first_layer(&document);
            assert_layer(&reopened, &layer_name(0), T_32, &holds, "new");
            set_transparency(&mut document, &layer_name(0), T_33);
            let (_, reopened) = written_first_layer(&document);
            let changed = [&[number(own(T_33))][..], &holds[1..]].concat();
            assert_layer(&reopened, &layer_name(0), T_33, &changed, "new, changed");
        }
    }
    for from in VERSIONS.into_iter().filter(|&version| version >= AC1021) {
        let data = stored(from, &[number(0x0300_00DF), letters(), behind.clone()]);
        for bytes_alone in [false, true] {
            let mut document = read_layers(from, &[vec![(APP, data.clone())]]);
            if bytes_alone {
                document.object_xdata.clear();
            }
            for to in VERSIONS.into_iter().filter(|&version| version < AC1021) {
                document.version = to;
                assert_text_refused(&document, APP, 7 * LETTERS);
            }
        }
    }
}

/// The same for one text that is more by itself than the data of an
/// application can be in the older format.
#[test]
fn a_text_too_long_for_a_whole_block_is_refused() {
    const COUNT: usize = 5000;
    let items = [number(0x0300_00DF), text(&"\u{15F}".repeat(COUNT)), XDataValue::Integer16(7)];
    for from in VERSIONS.into_iter().filter(|&version| version >= AC1021) {
        let mut document = read_layers(from, &[vec![(APP, stored(from, &items))]]);
        let (data, _) = written_first_layer(&document);
        assert_eq!(data, [stored(from, &items)], "{from:?}: written as read");
        document.object_xdata.clear();
        for to in VERSIONS.into_iter().filter(|&version| version < AC1021) {
            document.version = to;
            assert_text_refused(&document, APP, 7 * COUNT);
        }
    }
}

/// A text of another code page that was read is copied only at its own place:
/// where an item before it is taken away it is written anew, and refused.
#[test]
fn a_text_of_another_code_page_is_refused_once_the_data_beside_it_changes() {
    for version in VERSIONS.into_iter().filter(|&version| version < AC1021) {
        let second = letters_in_1254();
        let blocks = vec![(APP, stored(version, &[number(0x0300_00DF)])), (APP, second.clone())];
        let mut document = read_layers(version, &[blocks]);
        let (data, _) = written_first_layer(&document);
        assert_eq!(data, [stored(version, &[number(0x0300_00DF)]), second], "{version:?}");
        let layer = document.layers.get(&layer_name(0)).unwrap().handle;
        let mut held = ExtendedData::new();
        let mut record = ExtendedDataRecord::new(APP);
        record.values = vec![letters()];
        held.add_record(record);
        document.object_xdata.insert(layer, held);
        assert_text_refused(&document, APP, 7 * LETTERS);
    }
}

/// Data that fills the size an application's data can have takes no number at
/// its head, and the save is refused; with room for the number both are
/// written. A description's text has its limit in the formats before AC1021,
/// and a save with a longer one is refused.
#[test]
fn data_that_would_grow_too_large_is_refused() {
    let mut holds = vec![XDataValue::BinaryData(vec![7; 255]); 127];
    holds.push(XDataValue::BinaryData(vec![7; 126]));
    for version in VERSIONS {
        assert_eq!(stored(version, &holds).len(), 0x7FFF);
        let case = Case::kept(holds.clone(), T_33);
        assert_refused(&new_document(version, std::slice::from_ref(&case)), "writes no such record there");
        assert_refused(&new_document_by_field(version, &case), "encodes to 32772 bytes; a DWG XDATA block holds at most 32767");

        let mut holds = holds.clone();
        *holds.last_mut().unwrap() = XDataValue::BinaryData(vec![7; 121]);
        let mut document = new_document_by_field(version, &Case::kept(holds.clone(), T_33));
        document.layers.get_mut(&layer_name(0)).unwrap().description = "x".repeat(300);
        if version < AC1021 {
            assert_text_refused(&document, DESCRIPTION, 300);
            document.layers.get_mut(&layer_name(0)).unwrap().description = "x".repeat(255);
        }
        let (data, reopened) = written_first_layer(&document);
        assert_eq!(data, [stored(version, &[&[number(own(T_33))][..], &holds].concat())], "{version:?}");
        let layer = reopened.layers.get(&layer_name(0)).unwrap();
        assert_eq!(layer.transparency, T_33, "{version:?}");
        let held = reopened.object_xdata(layer.handle).and_then(|data| data.get_record(DESCRIPTION));
        let description = "x".repeat(if version < AC1021 { 255 } else { 300 });
        assert_eq!(layer.description, description, "{version:?}");
        assert_eq!(held.unwrap().values, [text(""), text(&description)], "{version:?}: description");
    }
}

fn assert_text_refused(document: &CadDocument, application: &str, bytes: usize) {
    let layer = document.layers.get(&layer_name(0)).unwrap().handle;
    let error = DwgWriter::write_to_vec(document).unwrap_err().to_string();
    let words = format!("has a string of {bytes} bytes; a DWG before 2007 holds at most 255");
    for part in [layer.to_string().as_str(), application, words.as_str()] {
        assert!(error.contains(part), "{part}: {error}");
    }
}

/// A description that was read and that nobody changed is written as it was
/// read, also where the drawing's own code page would need more bytes for it
/// than the format holds. A changed one is refused there.
#[test]
fn a_description_of_another_code_page_is_written_as_read_and_refused_once_changed() {
    for version in VERSIONS.into_iter().filter(|&version| version < AC1021) {
        let data = [stored(version, &[text("")]), letters_in_1254()].concat();
        let mut document = read_layers(version, &[vec![(DESCRIPTION, data.clone())]]);
        let description = &document.layers.get(&layer_name(0)).unwrap().description;
        assert_eq!(XDataValue::String(description.clone()), letters(), "{version:?}");
        assert_eq!(written_applications(&document), listed(vec![(DESCRIPTION, data)]), "{version:?}");
        document.layers.get_mut(&layer_name(0)).unwrap().description.push('x');
        assert_text_refused(&document, DESCRIPTION, 7 * LETTERS + 1);
    }
}

/// So is a text too long that stands beside the description, first or in a
/// second record, and it is copied where its block was read and stays.
#[test]
fn a_text_too_long_beside_a_description_is_copied_or_refused() {
    let before_2007 = || VERSIONS.into_iter().filter(|&version| version < AC1021);
    let long = text(&"x".repeat(300));
    let described = [text(""), text("described")];
    for version in before_2007() {
        for records in [
            vec![vec![long.clone(), text("described")]],
            vec![described.to_vec(), vec![long.clone()]],
        ] {
            let mut document = read_layers(version, &[vec![]]);
            let layer = document.layers.get_mut(&layer_name(0)).unwrap();
            layer.description = "described".into();
            let handle = layer.handle;
            for values in records {
                let mut record = ExtendedDataRecord::new(DESCRIPTION);
                record.values = values;
                document.object_xdata.entry(handle).or_default().add_record(record);
            }
            assert_text_refused(&document, DESCRIPTION, 300);
        }
        let first = [letters_in_1254(), stored(version, &[text("described")])].concat();
        let mut document = read_layers(version, &[vec![(DESCRIPTION, first.clone())]]);
        assert_eq!(written_applications(&document), listed(vec![(DESCRIPTION, first)]), "{version:?}");
        document.layers.get_mut(&layer_name(0)).unwrap().description.push('!');
        assert_text_refused(&document, DESCRIPTION, 7 * LETTERS);

        // Two blocks under this application are both copied, each in its place.
        let blocks = [stored(version, &described), letters_in_1254()];
        let blocks = blocks.map(|data| (DESCRIPTION, data)).to_vec();
        let document = read_layers(version, std::slice::from_ref(&blocks));
        assert_eq!(written_applications(&document), listed(blocks), "{version:?}");
    }
    for from in VERSIONS.into_iter().filter(|&version| version >= AC1021) {
        let data = stored(from, &[letters(), text("described")]);
        for bytes_alone in [false, true] {
            let mut document = read_layers(from, &[vec![(DESCRIPTION, data.clone())]]);
            if bytes_alone {
                document.object_xdata.clear();
            }
            for to in before_2007() {
                document.version = to;
                assert_text_refused(&document, DESCRIPTION, 7 * LETTERS);
            }
        }
    }
}

// ── The other data beside it, and the order ─────────────────────────────────

/// The first layer's data in the written file, as (application, bytes).
fn written_applications(document: &CadDocument) -> Vec<(String, Vec<u8>)> {
    let records = layer_records(&write(document), document.version);
    record(&records, &layer_name(0))
        .applications()
        .into_iter()
        .map(|(app, data)| (app.to_string(), data.to_vec()))
        .collect()
}

fn listed(blocks: Vec<(&str, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
    blocks.into_iter().map(|(app, data)| (app.to_string(), data)).collect()
}

/// The mark that a visual style gets before AC1024 joins the style's data
/// under `ACAD`; a value of a second record stays.
#[test]
fn a_visual_style_keeps_the_values_of_a_second_record() {
    use acadrust::objects::{ObjectType, VisualStyle};
    for version in [AC1015, AC1018, AC1021] {
        let mut document = CadDocument::with_version(version);
        let mut style = VisualStyle::new();
        let handle = document.allocate_handle();
        style.handle = handle;
        style.owner = document.header.acad_visualstyle_dict_handle;
        style.description = "two records".into();
        document.objects.insert(handle, ObjectType::VisualStyle(style));
        let dictionary = document.header.acad_visualstyle_dict_handle;
        if let Some(ObjectType::Dictionary(dictionary)) = document.objects.get_mut(&dictionary) {
            dictionary.add_entry("two records", handle);
        }
        for values in [vec![XDataValue::Integer32(7)], vec![XDataValue::Real(42.25)]] {
            let mut data = ExtendedDataRecord::new("ACAD");
            data.values = values;
            document.object_xdata.entry(handle).or_default().add_record(data);
        }
        let reopened = read(&write(&document));
        let data = reopened.object_xdata(handle).expect("the style's data");
        let values: Vec<_> = data.records().iter().flat_map(|record| record.values.clone()).collect();
        println!("{version:?}: {values:?}");
        assert!(values.contains(&XDataValue::Real(42.25)), "{version:?}: {values:?}");
        assert!(values.contains(&text("AcDbSavedByObjectVersion")), "{version:?}: {values:?}");
    }
}

/// Two stretches under the description's application on a layer nobody changed:
/// neither is lost beside a number that is kept, and they stay in the order
/// they were stored in, also where a caller changes the number.
#[test]
fn two_stretches_of_a_descriptions_data_are_both_written() {
    for version in VERSIONS {
        let first = stored(version, &[text(""), text("first"), number(3)]);
        let second = stored(version, &[text(""), text("second"), number(5)]);
        for (n, set) in [(own(T_32), T_32), (0, OPAQUE), (own(T_32), T_33)] {
            let document = {
                let blocks = vec![
                    (DESCRIPTION, first.clone()),
                    (APP, stored(version, &[number(n)])),
                    (DESCRIPTION, second.clone()),
                ];
                let mut document = read_layers(version, &[blocks]);
                set_transparency(&mut document, &layer_name(0), set);
                document
            };
            let data: Vec<_> = written_applications(&document)
                .into_iter()
                .filter(|(app, _)| app == DESCRIPTION)
                .map(|(_, data)| data)
                .collect();
            println!("{version:?}, {set:?}: {data:02X?}");
            assert_eq!(data, [first.clone(), second.clone()], "{version:?}, {set:?}");
        }
    }
}

/// The same where the text stands first, before a number or alone, and where
/// the layer's own number would go before it.
#[test]
fn a_text_too_long_at_the_head_is_refused() {
    let before_2007 = || VERSIONS.into_iter().filter(|&version| version < AC1021);
    for (long, bytes) in [(text(&"x".repeat(300)), 300), (letters(), 7 * LETTERS)] {
        for items in [vec![long.clone(), number(0x0300_00DF)], vec![long.clone()]] {
            for version in before_2007() {
                let case = Case::kept(items.clone(), OPAQUE);
                assert_refused(&new_document(version, std::slice::from_ref(&case)), "longer than the 255 bytes");
                let mut document = new_document_by_field(version, &case);
                assert_text_refused(&document, APP, bytes);
                set_transparency(&mut document, &layer_name(0), T_33);
                assert_text_refused(&document, APP, bytes);
            }
        }
    }
    for from in VERSIONS.into_iter().filter(|&version| version >= AC1021) {
        for items in [vec![letters(), number(0x0300_00DF)], vec![letters()]] {
            let mut document = read_layers(from, &[vec![(APP, stored(from, &items))]]);
            for bytes_alone in [false, true] {
                if bytes_alone {
                    document.object_xdata.clear();
                }
                for to in before_2007() {
                    document.version = to;
                    assert_text_refused(&document, APP, 7 * LETTERS);
                }
            }
        }
    }
}

/// A caller makes a zero of a minus zero and sets a transparency: both reach
/// the file.
#[test]
fn a_changed_sign_of_a_zero_is_written_beside_a_changed_number() {
    use acadrust::types::Vector3;
    let items = |lead, zero: f64| {
        vec![
            number(lead),
            XDataValue::Real(zero),
            XDataValue::Distance(zero),
            XDataValue::ScaleFactor(zero),
            XDataValue::Point3D(Vector3::new(1.0, zero, 2.0)),
        ]
    };
    let bytes = |lead: u32, zero: f64| {
        let mut bytes = vec![71];
        bytes.extend(lead.to_le_bytes());
        for code in [40, 41, 42] {
            bytes.push(code);
            bytes.extend(zero.to_le_bytes());
        }
        bytes.push(10);
        for value in [1.0, zero, 2.0] {
            bytes.extend(value.to_le_bytes());
        }
        bytes
    };
    for version in VERSIONS {
        for (read_zero, zero) in [(-0.0, 0.0), (0.0, -0.0)] {
            let mut document = read_layers(version, &[vec![(APP, bytes(0x0300_00DF, read_zero))]]);
            change_through_the_field(&mut document, &layer_name(0), &items(0x0300_00DF, zero));
            for (set, lead) in [(T_32, 0x0300_00DF), (T_33, own(T_33))] {
                set_transparency(&mut document, &layer_name(0), set);
                let (data, _) = written_first_layer(&document);
                assert_eq!(data, [bytes(lead, zero)], "{version:?}, {read_zero:?}, {set:?}");
            }
        }
    }
}

/// A real that is no number is the item that was read: the text of another
/// code page beside it is left as it was.
#[test]
fn a_real_that_is_no_number_leaves_a_text_of_another_code_page_beside_it() {
    for version in VERSIONS.into_iter().filter(|&version| version < AC1021) {
        let bytes = |lead: u32| {
            let mut bytes = stored(version, &[number(lead), XDataValue::Real(f64::NAN)]);
            bytes.push(12);
            [f64::NAN, 1.0, f64::NAN].iter().for_each(|value| bytes.extend(value.to_le_bytes()));
            bytes.extend(letters_in_1254());
            bytes
        };
        let mut document = read_layers(version, &[vec![(APP, bytes(0x0300_00DF))]]);
        for (set, lead) in [(T_32, 0x0300_00DF), (T_33, own(T_33))] {
            set_transparency(&mut document, &layer_name(0), set);
            let (data, reopened) = written_first_layer(&document);
            assert_eq!(data, [bytes(lead)], "{version:?}, {set:?}");
            assert_eq!(transparency_of_first(&reopened), set);
        }
    }
}

/// Where nothing of a first stretch can be taken over, a second one still
/// stands where it stood among the other applications.
#[test]
fn a_second_stretch_keeps_its_place_where_the_first_is_not_taken_over() {
    for from in VERSIONS {
        for (n, set) in [(0, OPAQUE), (0x0300_00DF, OPAQUE), (0x0300_00DF, T_32), (0, T_33)] {
            let second = [number(n), text("second")];
            let zebra = |version| stored(version, &[number(0x0300_00AA)]);
            let aardvark = |version| stored(version, &[XDataValue::Integer16(17)]);
            let mut document = read_layers(
                from,
                &[vec![
                    (APP, UNKNOWN_ITEM.to_vec()),
                    (ZEBRA, zebra(from)),
                    (APP, stored(from, &second)),
                    (AARDVARK, aardvark(from)),
                ]],
            );
            set_transparency(&mut document, &layer_name(0), set);
            for to in VERSIONS.into_iter().filter(|&to| !same_text_storage(from, to)) {
                document.version = to;
                let says_the_same = (n == 0) == (set == OPAQUE) && set != T_33;
                let mut data = stored(to, &second);
                if !says_the_same {
                    data.splice(0..0, stored(to, &[number(own(set))]));
                }
                let expected = listed(vec![(ZEBRA, zebra(to)), (APP, data), (AARDVARK, aardvark(to))]);
                assert_eq!(written_applications(&document), expected, "{from:?} to {to:?}, {n:#X}, {set:?}");
            }
        }
    }
}

/// Items put over bytes with an item the library does not know, on an opaque
/// layer: with a whole number among them they are written, without one the
/// bytes are; a transparency set beside them does not turn the first of these.
#[test]
fn which_data_is_written_where_items_are_put_over_an_item_the_library_does_not_know() {
    let with_a_number = [text("put"), number(7)];
    let without = [text("put")];
    for from in VERSIONS {
        for (items, set, bytes_stay) in [
            (&with_a_number[..], OPAQUE, false),
            (&without[..], OPAQUE, true),
            (&with_a_number[..], T_33, false),
            (&without[..], T_33, false),
        ] {
            let mut document = read_layers(from, &[vec![(APP, before_unknown(from, &[number(0)]))]]);
            let handle = document.layers.get(&layer_name(0)).unwrap().handle;
            let mut put = ExtendedDataRecord::new(APP);
            put.values = items.to_vec();
            document.object_xdata.entry(handle).or_default().upsert_record(put);
            set_transparency(&mut document, &layer_name(0), set);
            for to in VERSIONS {
                document.version = to;
                let (data, reopened) = written_first_layer(&document);
                println!("{from:?} to {to:?}, {items:?}, {set:?}: {data:02X?}");
                let expected = if bytes_stay && same_text_storage(from, to) {
                    before_unknown(to, &[number(0)])
                } else if set == OPAQUE {
                    stored(to, items)
                } else {
                    stored(to, &[&[number(own(set))][..], items].concat())
                };
                assert_eq!(data, [expected], "{from:?} to {to:?}, {items:?}, {set:?}");
                assert_eq!(transparency_of_first(&reopened), set, "{from:?} to {to:?}");
            }
        }
    }
}

/// Two records of one application on a FIELD are two blocks, here as on every
/// object: each as it was given, in their order.
#[test]
fn a_field_with_two_records_of_one_application_is_written() {
    use acadrust::classes::{DxfClass, ProxyFlags};
    use acadrust::objects::{Field, ObjectType};
    // Formats before AC1018 have no FIELD.
    for version in VERSIONS.into_iter().filter(|&version| version >= AC1018) {
        let mut document = CadDocument::with_version(version);
        register(&mut document, ZEBRA);
        let mut class = DxfClass::new("FIELD", "AcDbField");
        class.proxy_flags = ProxyFlags(1152);
        document.classes.add_or_update(class);
        let owner = document.header.named_objects_dict_handle;
        let mut field = Field { handle: document.allocate_handle(), owner, ..Default::default() };
        let handle = field.handle;
        for last in [text("one"), XDataValue::Real(2.5)] {
            let mut data = ExtendedDataRecord::new(ZEBRA);
            data.values = vec![XDataValue::Integer16(field.xdata.len() as i16), last];
            field.xdata.add_record(data);
        }
        document.objects.insert(handle, ObjectType::Field(Box::new(field)));
        if let Some(ObjectType::Dictionary(dictionary)) = document.objects.get_mut(&owner) {
            dictionary.add_entry("TWO_RECORDS", handle);
        }
        let reopened = read(&write(&document));
        let Some(ObjectType::Field(field)) = reopened.objects.get(&handle) else {
            panic!("{version:?}: the FIELD is read back");
        };
        let records: Vec<_> = field.xdata.records().iter().map(|record| record.values.clone()).collect();
        println!("{version:?}: {records:?}");
        let given = [[XDataValue::Integer16(0), text("one")], [XDataValue::Integer16(1), XDataValue::Real(2.5)]];
        assert_eq!(records, given, "{version:?}");
    }
}
