//! IMAGEDEF keeps its `{ACAD_REACTORS}` list (one IMAGEDEF_REACTOR per
//! image) through DWG and DXF round trips.

use std::io::Cursor;

use acadrust::entities::{EntityType, RasterImage};
use acadrust::objects::{ImageDefinition, ImageDefinitionReactor, ObjectType};
use acadrust::{
    CadDocument, DwgReader, DwgWriter, DxfReader, DxfVersion, DxfWriter, Handle, Vector3,
};

/// Definition D, image I using it, reactor R owned by I, `D.reactors = [R]`.
fn image_document() -> (CadDocument, Handle, Handle, Handle) {
    let (mut doc, def, image, reactor_handle) = image_document_without_list();
    definition_mut(&mut doc, def).reactors = vec![reactor_handle];
    (doc, def, image, reactor_handle)
}

/// As `image_document`, but the definition's reactor list is left empty.
fn image_document_without_list() -> (CadDocument, Handle, Handle, Handle) {
    let mut doc = CadDocument::with_version(DxfVersion::AC1032);
    let mut definition = ImageDefinition::with_dimensions("photo.png", 64, 32);
    definition.handle = doc.allocate_handle();
    definition.owner = doc.header.named_objects_dict_handle;
    let def = definition.handle;
    doc.objects
        .insert(def, ObjectType::ImageDefinition(definition));
    if let Some(ObjectType::Dictionary(root)) =
        doc.objects.get_mut(&doc.header.named_objects_dict_handle)
    {
        root.add_entry("IMAGE_TEST", def);
    }

    let mut image = RasterImage::new("photo.png", Vector3::ZERO, 64.0, 32.0);
    image.definition_handle = Some(def);
    let image = doc.add_entity(EntityType::RasterImage(Box::new(image))).unwrap();

    let mut reactor = ImageDefinitionReactor::new(image);
    reactor.handle = doc.allocate_handle();
    reactor.owner = image;
    let reactor_handle = reactor.handle;
    doc.objects
        .insert(reactor_handle, ObjectType::ImageDefinitionReactor(reactor));
    if let Some(EntityType::RasterImage(image)) = doc.get_entity_mut(image) {
        image.definition_reactor_handle = Some(reactor_handle);
    }
    (doc, def, image, reactor_handle)
}

fn definition(doc: &CadDocument, handle: Handle) -> &ImageDefinition {
    match doc.objects.get(&handle) {
        Some(ObjectType::ImageDefinition(definition)) => definition,
        other => panic!("IMAGEDEF {handle:?} missing: {other:?}"),
    }
}

fn definition_mut(doc: &mut CadDocument, handle: Handle) -> &mut ImageDefinition {
    match doc.objects.get_mut(&handle) {
        Some(ObjectType::ImageDefinition(definition)) => definition,
        _ => panic!("IMAGEDEF {handle:?} missing"),
    }
}

fn reactor(doc: &CadDocument, handle: Handle) -> &ImageDefinitionReactor {
    match doc.objects.get(&handle) {
        Some(ObjectType::ImageDefinitionReactor(reactor)) => reactor,
        other => panic!("IMAGEDEF_REACTOR {handle:?} missing: {other:?}"),
    }
}

fn dwg_round_trip(doc: &CadDocument) -> CadDocument {
    let bytes = DwgWriter::write_to_vec(doc).unwrap();
    DwgReader::from_stream(Cursor::new(bytes)).read().unwrap()
}

fn dxf_text(doc: &CadDocument) -> String {
    String::from_utf8(DxfWriter::new(doc).write_to_vec().unwrap()).unwrap()
}

fn dxf_round_trip(doc: &CadDocument) -> CadDocument {
    DxfReader::from_reader(Cursor::new(dxf_text(doc).into_bytes()))
        .unwrap()
        .read()
        .unwrap()
}

fn image_reactor_handle(doc: &CadDocument, image: Handle) -> Option<Handle> {
    match doc.get_entity(image) {
        Some(EntityType::RasterImage(image)) => image.definition_reactor_handle,
        other => panic!("IMAGE {image:?} missing: {other:?}"),
    }
}

/// The IMAGEDEF record's reactor handles in DXF text (empty without a group).
fn dxf_imagedef_reactors(text: &str, def: Handle) -> Vec<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let start = lines
        .windows(4)
        .position(|w| w[1] == "IMAGEDEF" && w[3] == format!("{:X}", def.value()))
        .expect("IMAGEDEF record");
    let record: Vec<&str> = lines[start + 4..]
        .as_chunks::<2>().0.iter()
        .map(|pair| pair[1])
        .take_while(|value| *value != "AcDbRasterImageDef")
        .collect();
    match record.iter().position(|value| *value == "{ACAD_REACTORS") {
        Some(open) => record[open + 1..]
            .iter()
            .take_while(|value| **value != "}")
            .map(|value| value.to_string())
            .collect(),
        None => Vec::new(),
    }
}

/// A file that carries the group (as AutoCAD writes it) keeps it through
/// DXF -> DXF and DXF -> DWG -> DXF. Uses only the text, no struct field.
#[test]
fn imagedef_reactor_group_from_dxf_is_written_back() {
    let (doc, def, _, reactor_handle) = image_document_without_list();
    let reactor_hex = format!("{:X}", reactor_handle.value());
    let text = dxf_text(&doc);
    let mut lines: Vec<&str> = text.lines().map(str::trim).collect();
    let start = lines
        .windows(4)
        .position(|w| w[1] == "IMAGEDEF" && w[3] == format!("{:X}", def.value()))
        .expect("IMAGEDEF record");
    // The writer lists the reactors it derives for a definition without a
    // list; replace that group with the file's own.
    if lines[start + 5] == "{ACAD_REACTORS" {
        let close = (start + 5..lines.len())
            .step_by(2)
            .find(|&k| lines[k] == "}")
            .expect("reactor group end");
        lines.drain(start + 4..close + 1);
    }
    let group = [
        "102",
        "{ACAD_REACTORS",
        "330",
        reactor_hex.as_str(),
        "102",
        "}",
    ];
    lines.splice(start + 4..start + 4, group);
    let source = format!("{}\n", lines.join("\n"));
    let expected = vec![reactor_hex.clone()];
    assert_eq!(dxf_imagedef_reactors(&source, def), expected);

    let loaded = DxfReader::from_reader(Cursor::new(source.into_bytes()))
        .unwrap()
        .read()
        .unwrap();
    assert_eq!(
        dxf_imagedef_reactors(&dxf_text(&loaded), def),
        expected,
        "DXF -> DXF"
    );
    let via_dwg = dwg_round_trip(&loaded);
    assert_eq!(
        dxf_imagedef_reactors(&dxf_text(&via_dwg), def),
        expected,
        "DXF -> DWG -> DXF"
    );
}

#[test]
fn imagedef_reactors_survive_dwg_round_trip() {
    let (doc, def, image, reactor_handle) = image_document();
    let loaded = dwg_round_trip(&doc);
    assert_eq!(definition(&loaded, def).reactors, vec![reactor_handle]);
    assert_eq!(
        definition(&loaded, def).owner,
        doc.header.named_objects_dict_handle
    );
    assert_eq!(reactor(&loaded, reactor_handle).owner, image);
    assert_eq!(reactor(&loaded, reactor_handle).image_handle, image);
    assert_eq!(image_reactor_handle(&loaded, image), Some(reactor_handle));

    // A second trip writes the list once, from the field.
    let again = dwg_round_trip(&loaded);
    assert_eq!(definition(&again, def).reactors, vec![reactor_handle]);
}

/// A definition whose list was emptied is written with the reactors the
/// drawing gives it: its dictionary and each image's reactor.
#[test]
fn emptied_imagedef_reactors_are_derived_after_dwg_load() {
    let (doc, def, _, reactor_handle) = image_document();
    let mut loaded = dwg_round_trip(&doc);
    definition_mut(&mut loaded, def).reactors.clear();
    let again = dwg_round_trip(&loaded);
    let owner = definition(&again, def).owner;
    assert_eq!(definition(&again, def).reactors, vec![owner, reactor_handle]);
}

#[test]
fn imagedef_without_reactors_gets_derived_ones() {
    let (mut doc, def, _, reactor_handle) = image_document();
    definition_mut(&mut doc, def).reactors.clear();
    let owner = definition(&doc, def).owner;
    let expected = vec![owner, reactor_handle];
    assert_eq!(definition(&dwg_round_trip(&doc), def).reactors, expected);
    assert_eq!(definition(&dxf_round_trip(&doc), def).reactors, expected);
}

#[test]
fn imagedef_reactors_survive_dxf_round_trip() {
    let (doc, def, image, reactor_handle) = image_document();
    assert_eq!(
        dxf_imagedef_reactors(&dxf_text(&doc), def),
        vec![format!("{:X}", reactor_handle.value())]
    );

    let loaded = dxf_round_trip(&doc);
    assert_eq!(definition(&loaded, def).reactors, vec![reactor_handle]);
    assert_eq!(
        definition(&loaded, def).owner,
        doc.header.named_objects_dict_handle
    );
    assert_eq!(reactor(&loaded, reactor_handle).owner, image);
    assert_eq!(reactor(&loaded, reactor_handle).image_handle, image);
}

/// The record of an image's reactor states one number of its own, the version
/// of its class. A save writes the number that was read.
///
/// The library shows a caller no such number, so every test here reads the
/// record out of the file, by the file's own index of handles.
mod class_version {
    use acadrust::entities::RawRecord;
    use acadrust::io::dwg::dwg_reference_type::DwgReferenceType;
    use acadrust::io::dwg::dwg_stream_readers::{
        classes_reader::read_classes_with_encoding, handle_reader::read_handles,
        merged_reader::DwgMergedReader, object_reader::DwgObjectReader,
    };
    use acadrust::io::dwg::dwg_stream_writers::DwgMergedWriter;
    use acadrust::io::dwg::DwgVersion;
    use acadrust::io::dxf::code_page::encoding_from_dwg_code_page;
    use acadrust::tables::Layer;

    use super::*;

    const CLASS: &str = "IMAGEDEF_REACTOR";
    const FORMATS: [DxfVersion; 6] = [
        DxfVersion::AC1015,
        DxfVersion::AC1018,
        DxfVersion::AC1021,
        DxfVersion::AC1024,
        DxfVersion::AC1027,
        DxfVersion::AC1032,
    ];

    /// The two ways to read a drawing.
    #[derive(Clone, Copy, Debug)]
    enum Reading {
        Ordinary,
        AsStored,
    }

    const READINGS: [Reading; 2] = [Reading::Ordinary, Reading::AsStored];

    impl Reading {
        fn read(self, file: &[u8]) -> CadDocument {
            let reader = DwgReader::from_stream(Cursor::new(file));
            let mut reader = match self {
                Self::Ordinary => reader,
                Self::AsStored => reader.with_stored_form(),
            };
            reader.read().unwrap_or_else(|error| panic!("{self:?} read: {error}"))
        }
    }

    /// What a reactor's record holds beside the version of its class.
    #[derive(Clone, Debug, PartialEq)]
    struct Rest {
        class: String,
        handle: Handle,
        extended_data: Vec<(u64, Vec<u8>)>,
        owner: Handle,
        reactors: Vec<u64>,
        extension_dictionary: Option<u64>,
        has_data_in_store: bool,
        main_bits: Vec<bool>,
        text_bits: Vec<bool>,
        references: Vec<u64>,
    }

    struct Record {
        /// The number that the file's records of this class bear.
        code: i16,
        raw_data: Vec<u8>,
        class_version: i32,
        rest: Rest,
    }

    /// The record of the reactor `handle` as it stands in `file`.
    fn record(file: &[u8], handle: Handle) -> Record {
        let mut reader = DwgReader::from_stream(Cursor::new(file));
        let header = reader.read_file_header().expect("file header");
        let version = DxfVersion::from_version_string(&header.version_string);
        let encoding = encoding_from_dwg_code_page(header.code_page);
        let mut section = |name| {
            reader.get_section_buffer(name, &header).unwrap_or_else(|error| panic!("{name}: {error}"))
        };
        let classes = section("AcDb:Classes");
        let classes = read_classes_with_encoding(&classes, version, header.acad_maintenance_version, encoding)
            .expect("classes");
        let index = read_handles(&section("AcDb:Handles")).expect("index of handles");
        let offset = index.get(&handle.value())
            .unwrap_or_else(|| panic!("{version:?}: {handle:?} is not in the file's index"));
        let offset = usize::try_from(offset - header.objects_base_offset).expect("offset of the record");
        let objects = DwgObjectReader::with_encoding(section("AcDb:AcDbObjects"), version, Default::default(), encoding)
            .expect("objects");

        let (code, bits) = objects.read_record_at(offset).expect("record of the reactor");
        let class = classes.iter().find(|class| class.class_number == code).expect("class of the record");
        decoded(&objects, code, bits, class.dxf_name.clone())
    }

    /// The record of the reactor `handle` as `doc` gives it without a file.
    fn single_record(doc: &CadDocument, handle: Handle) -> Record {
        let raw = DwgWriter::encode_records(doc, [handle]).expect("encode the record")
            .remove(&handle).expect("the reactor is encoded");
        let objects = DwgObjectReader::new(Vec::new(), raw.version, Default::default()).unwrap();
        let (code, bits) = objects.read_raw_record(&raw.data, raw.handle_bits).expect("record of the reactor");
        let class = doc.classes.iter().find(|class| class.class_number == code).expect("class of the record");
        decoded(&objects, code, bits, class.dxf_name.clone())
    }

    fn decoded(objects: &DwgObjectReader, code: i16, mut bits: DwgMergedReader, class: String) -> Record {
        let raw_data = bits.raw_merged_data();
        let common = objects.read_common_non_entity_data(&mut bits, code);
        let class_version = bits.read_bit_long();
        let main_bits = (0..bits.main_remaining_bits()).map(|_| bits.read_bit()).collect();
        let text_bits = (0..bits.text_remaining_bits()).map(|_| bits.read_text_bit()).collect();
        let mut references = Vec::new();
        while bits.handle_remaining_bits() >= 8 {
            references.push(bits.read_handle());
        }
        bits.check_error().expect("the record is whole");
        Record {
            code,
            raw_data,
            class_version,
            rest: Rest {
                class,
                handle: Handle::from(common.common.handle),
                extended_data: common.common.eed_raw,
                owner: Handle::from(common.owner_handle),
                reactors: common.reactors,
                extension_dictionary: common.xdictionary_handle,
                has_data_in_store: common.has_ds_data,
                main_bits,
                text_bits,
                references,
            },
        }
    }

    /// The record of a reactor of `image`, put together bit by bit.
    fn reactor_record(version: DxfVersion, code: i16, handle: Handle, image: Handle, class_version: i32) -> RawRecord {
        let dwg = DwgVersion::from_dxf_version(version).unwrap();
        let mut writer = DwgMergedWriter::new(dwg, version);
        writer.write_object_type(code);
        if !dwg.r2010_plus() {
            writer.save_position_for_size();
        }
        writer.main_mut().write_handle_undefined(handle.value());
        writer.write_bit_short(0); // no extended data
        writer.write_handle(DwgReferenceType::SoftPointer, image.value());
        writer.write_bit_long(0); // no reactors
        if dwg.r2004_plus() {
            writer.write_bit(true); // no extension dictionary
        } else {
            writer.write_handle(DwgReferenceType::HardOwnership, 0);
        }
        if dwg.r2013_plus(version) {
            writer.write_bit(false); // nothing in the data store
        }
        writer.write_bit_long(class_version);
        let data = writer.merge();
        let handle_bits = data.len() as i64 * 8 - writer.handle_start_bits();
        RawRecord { data, handle_bits, version }
    }

    /// Another image of `def` with a reactor of its own.
    fn add_image(doc: &mut CadDocument, def: Handle) -> (Handle, Handle) {
        let mut image = RasterImage::new("photo.png", Vector3::new(100.0, 0.0, 0.0), 64.0, 32.0);
        image.definition_handle = Some(def);
        let image = doc.add_entity(EntityType::RasterImage(Box::new(image))).unwrap();
        let handle = doc.allocate_handle();
        put_reactor(doc, handle, image, image);
        if let Some(EntityType::RasterImage(image)) = doc.get_entity_mut(image) {
            image.definition_reactor_handle = Some(handle);
        }
        (image, handle)
    }

    /// Takes out what `doc` has under `handle` and puts a new reactor there,
    /// built whole as a caller can: the type's public fields are these three.
    fn put_reactor(doc: &mut CadDocument, handle: Handle, owner: Handle, image: Handle) {
        doc.objects.remove(&handle);
        let reactor = ImageDefinitionReactor { handle, owner, image_handle: image };
        doc.objects.insert(handle, ObjectType::ImageDefinitionReactor(reactor));
    }

    /// A drawing with a definition and two images of it.
    struct Source {
        file: Vec<u8>,
        definition: Handle,
        image: Handle,
        /// The reactor of `image`, whose record states a version of the test's
        /// own.
        reactor: Handle,
        record: Record,
        other_image: Handle,
        other_reactor: Handle,
        other_record: Record,
    }

    /// The reactor of the other image states 0.
    fn source(version: DxfVersion, class_version: i32) -> Source {
        source_of_two(version, class_version, 0)
    }

    fn source_of_two(version: DxfVersion, class_version: i32, other_class_version: i32) -> Source {
        let (mut doc, definition, image, reactor) = image_document();
        doc.version = version;
        let (other_image, other_reactor) = add_image(&mut doc, definition);
        let plain = DwgWriter::write_to_vec(&doc).expect("write the plain drawing");

        // The same drawing again, with both records put in by their bits.
        let put_in = [(reactor, image, class_version), (other_reactor, other_image, other_class_version)];
        let mut carrier = Reading::Ordinary.read(&plain);
        let raw = put_in.map(|(handle, owner, class_version)| {
            let code = record(&plain, handle).code;
            let raw = reactor_record(version, code, handle, owner, class_version);
            carrier.objects.insert(handle, ObjectType::Unknown {
                type_name: CLASS.into(),
                handle,
                owner,
                raw_dxf_codes: None,
                raw_dwg_data: Some(raw.data.clone()),
                raw_dwg_handle_bits: raw.handle_bits,
                raw_dwg_version: Some(version),
            });
            raw.data
        });
        let file = DwgWriter::write_to_vec(&carrier).expect("write the source");

        let records = put_in.map(|(handle, _, _)| record(&file, handle));
        for ((record, raw), (handle, owner, class_version)) in records.iter().zip(&raw).zip(put_in) {
            assert_eq!(record.class_version, class_version, "{version:?}: the version in the source's record");
            assert_eq!(&record.raw_data, raw, "{version:?}: the source holds the record as it was put in");
            assert_eq!(record.rest, self::record(&plain, handle).rest, "{version:?}: the record beside the version");
            assert_eq!((record.rest.class.as_str(), record.rest.owner), (CLASS, owner), "{version:?}");
        }
        let [record, other_record] = records;
        Source { file, definition, image, reactor, record, other_image, other_reactor, other_record }
    }

    fn save(doc: &mut CadDocument, format: DxfVersion) -> Vec<u8> {
        doc.version = format;
        let file = DwgWriter::write_to_vec(doc).unwrap_or_else(|error| panic!("save as {format:?}: {error}"));
        assert_eq!(&file[..6], format.as_str().as_bytes(), "the format of the written file");
        file
    }

    /// Saves `doc` in `format` and gives the record of `handle` out of the file.
    fn saved(doc: &mut CadDocument, format: DxfVersion, handle: Handle) -> Record {
        record(&save(doc, format), handle)
    }

    /// Notes in `lost` a written version that is not the one read. The rest of
    /// the record has to be `rest` in any case.
    fn check(source: &Record, rest: &Rest, written: &Record, way: &str, lost: &mut Vec<String>) {
        assert_eq!(&written.rest, rest, "{way}: the record beside the version of its class");
        if written.class_version != source.class_version {
            lost.push(format!("{way}: read {}, written {}", source.class_version, written.class_version));
        }
    }

    fn assert_none_lost(lost: &[String]) {
        assert!(lost.is_empty(), "the version of the reactor's class is lost:\n{}", lost.join("\n"));
    }

    /// `source` in one format, read in both ways and saved in every format.
    fn check_kept(version: DxfVersion) {
        let mut lost = Vec::new();
        for class_version in [1, 2, 300, 70_000] {
            let source = source(version, class_version);
            for reading in READINGS {
                let mut doc = reading.read(&source.file);
                for format in FORMATS {
                    let written = saved(&mut doc, format, source.reactor);
                    let way = format!("{version:?}, {reading:?}, saved as {format:?}");
                    check(&source.record, &source.record.rest, &written, &way, &mut lost);
                }
            }
        }
        assert_none_lost(&lost);
    }

    #[test]
    fn version_read_from_ac1015_is_written() {
        check_kept(DxfVersion::AC1015);
    }

    #[test]
    fn version_read_from_ac1018_is_written() {
        check_kept(DxfVersion::AC1018);
    }

    #[test]
    fn version_read_from_ac1021_is_written() {
        check_kept(DxfVersion::AC1021);
    }

    #[test]
    fn version_read_from_ac1024_is_written() {
        check_kept(DxfVersion::AC1024);
    }

    #[test]
    fn version_read_from_ac1027_is_written() {
        check_kept(DxfVersion::AC1027);
    }

    #[test]
    fn version_read_from_ac1032_is_written() {
        check_kept(DxfVersion::AC1032);
    }

    #[test]
    fn each_of_two_reactors_is_written_with_its_own_version() {
        let mut lost = Vec::new();
        for version in FORMATS {
            let source = source_of_two(version, 1, 300);
            for reading in READINGS {
                let file = save(&mut reading.read(&source.file), version);
                for (name, handle, record_read) in [
                    ("the first of two", source.reactor, &source.record),
                    ("the second of two", source.other_reactor, &source.other_record),
                ] {
                    let way = format!("{version:?}, {reading:?}, {name}");
                    check(record_read, &record_read.rest, &record(&file, handle), &way, &mut lost);
                }
            }
        }
        assert_none_lost(&lost);
    }

    #[test]
    fn version_is_written_from_a_clone_of_the_document() {
        let mut lost = Vec::new();
        for version in FORMATS {
            let source = source(version, 2);
            for reading in READINGS {
                let doc = reading.read(&source.file);
                let mut clone = doc.clone();
                drop(doc);
                let written = saved(&mut clone, version, source.reactor);
                let way = format!("{version:?}, {reading:?}, a clone");
                check(&source.record, &source.record.rest, &written, &way, &mut lost);
                let other = saved(&mut clone, version, source.other_reactor);
                assert_eq!(other.class_version, 0, "{way}: the other image's reactor, read with 0");
            }
        }
        assert_none_lost(&lost);
    }

    #[test]
    fn version_is_in_a_record_that_is_encoded_without_a_file() {
        let mut lost = Vec::new();
        for version in FORMATS {
            let source = source(version, 2);
            for reading in READINGS {
                let doc = reading.read(&source.file);
                let encoded = single_record(&doc, source.reactor);
                let way = format!("{version:?}, {reading:?}, encoded alone");
                check(&source.record, &source.record.rest, &encoded, &way, &mut lost);
            }
        }
        assert_none_lost(&lost);
    }

    /// A layer states the reactor's handle. The library keeps the layer where
    /// it is and moves the reactor.
    #[test]
    fn version_follows_a_reactor_that_a_layer_drives_from_its_handle() {
        let mut lost = Vec::new();
        for version in FORMATS {
            let source = source(version, 2);
            for reading in READINGS {
                let way = format!("{version:?}, {reading:?}, moved");
                let mut doc = reading.read(&source.file);
                let mut layer = Layer::new("At the reactor's handle");
                layer.handle = source.reactor;
                doc.layers.add(layer).expect("add the layer");
                doc.resolve_references();

                let moved = doc.objects.iter().find_map(|(handle, object)| match object {
                    ObjectType::ImageDefinitionReactor(reactor) if reactor.image_handle == source.image => {
                        Some(*handle)
                    }
                    _ => None,
                });
                let moved = moved.expect("the image's reactor under its new handle");
                assert_ne!(moved, source.reactor, "{way}: the reactor has another handle");
                let written = saved(&mut doc, version, moved);
                let rest = Rest { handle: moved, ..source.record.rest.clone() };
                check(&source.record, &rest, &written, &way, &mut lost);
            }
        }
        assert_none_lost(&lost);
    }

    #[test]
    fn control_a_version_of_0_is_written_as_0() {
        for version in FORMATS {
            let source = source(version, 0);
            for reading in READINGS {
                let mut doc = reading.read(&source.file);
                let encoded = single_record(&doc, source.reactor);
                assert_eq!(encoded.class_version, 0, "{version:?}, {reading:?}: the version encoded alone");
                assert_eq!(encoded.rest, source.record.rest, "{version:?}, {reading:?}: the rest, encoded alone");
                for format in FORMATS {
                    let written = saved(&mut doc, format, source.reactor);
                    let way = format!("{version:?}, {reading:?}, saved as {format:?}");
                    assert_eq!(written.class_version, 0, "{way}: the version written for a version of 0");
                    assert_eq!(written.rest, source.record.rest, "{way}: the rest of the record");
                }
            }
        }
    }

    #[test]
    fn control_a_reactor_the_caller_makes_is_written_with_0() {
        for version in FORMATS {
            let (mut doc, _, _, reactor) = image_document();
            let written = saved(&mut doc, version, reactor);
            assert_eq!(written.class_version, 0, "{version:?}: a reactor in a document made from nothing");

            let source = source(version, 2);
            for reading in READINGS {
                let mut doc = reading.read(&source.file);
                let (_, added) = add_image(&mut doc, source.definition);
                let written = saved(&mut doc, version, added);
                assert_eq!(written.class_version, 0, "{version:?}, {reading:?}: a reactor added to what was read");
            }
        }
    }

    /// The reactor that was read with 2 is taken out, and its image gets one
    /// that the caller makes, under a handle of its own.
    #[test]
    fn control_a_new_reactor_of_the_same_image_does_not_get_the_version() {
        for version in FORMATS {
            let source = source(version, 2);
            for reading in READINGS {
                let mut doc = reading.read(&source.file);
                doc.objects.remove(&source.reactor).expect("the reactor that was read");
                let new = doc.allocate_handle();
                assert_ne!(new, source.reactor);
                put_reactor(&mut doc, new, source.image, source.image);
                match doc.get_entity_mut(source.image) {
                    Some(EntityType::RasterImage(image)) => image.definition_reactor_handle = Some(new),
                    other => panic!("the image: {other:?}"),
                }
                let written = saved(&mut doc, version, new);
                let way = format!("{version:?}, {reading:?}");
                assert_eq!(written.class_version, 0, "{way}: the version written for a new reactor of the image");
                let rest = Rest { handle: new, ..source.record.rest.clone() };
                assert_eq!(written.rest, rest, "{way}: the rest of the record");
            }
        }
    }

    /// Puts another reactor under the handle of the one that was read with 2.
    /// `links` gives its owner and its image. The number read is not its own.
    fn check_not_passed_on(links: impl Fn(&Source) -> (Handle, Handle)) {
        for version in FORMATS {
            let source = source(version, 2);
            let (owner, image) = links(&source);
            for reading in READINGS {
                let mut doc = reading.read(&source.file);
                put_reactor(&mut doc, source.reactor, owner, image);
                let written = saved(&mut doc, version, source.reactor);
                let way = format!("{version:?}, {reading:?}");
                assert_eq!(written.class_version, 0, "{way}: the version written for another reactor");
                let rest = Rest { owner, ..source.record.rest.clone() };
                assert_eq!(written.rest, rest, "{way}: the rest of the record");
            }
        }
    }

    #[test]
    fn control_a_reactor_of_another_image_does_not_get_the_version() {
        check_not_passed_on(|source| (source.other_image, source.other_image));
    }

    #[test]
    fn control_a_reactor_with_another_owner_alone_does_not_get_the_version() {
        check_not_passed_on(|source| (source.other_image, source.image));
    }

    #[test]
    fn control_a_reactor_with_another_image_alone_does_not_get_the_version() {
        check_not_passed_on(|source| (source.image, source.other_image));
    }

    #[test]
    fn control_a_save_as_dxf_writes_2() {
        for version in FORMATS {
            for class_version in [0, 300] {
                let source = source(version, class_version);
                for reading in READINGS {
                    let text = dxf_text(&reading.read(&source.file));
                    let lines: Vec<&str> = text.lines().map(str::trim).collect();
                    let handle = format!("{:X}", source.reactor.value());
                    let pairs: Vec<(&str, &str)> = lines.as_chunks::<2>().0.iter().map(|pair| (pair[0], pair[1])).collect();
                    let record = pairs
                        .chunk_by(|_, next| next.0 != "0")
                        .find(|record| record[0] == ("0", CLASS) && record.contains(&("5", handle.as_str())))
                        .expect("record of the reactor in the DXF");
                    let written: Vec<&str> =
                        record.iter().filter(|(code, _)| *code == "90").map(|(_, value)| *value).collect();
                    assert_eq!(written, ["2"], "{version:?}, {reading:?}: read {class_version}, group 90");
                }
            }
        }
    }

    /// A limit, and no promise: a reactor that is the same in every public
    /// field, its handle, its owner and its image, cannot be told from the one
    /// that was read. This prints what is written for one and asserts nothing
    /// of it.
    #[test]
    fn limit_a_reactor_the_same_in_every_field_cannot_be_told_from_the_one_read() {
        for version in FORMATS {
            let source = source(version, 2);
            for reading in READINGS {
                let mut doc = reading.read(&source.file);
                let taken = doc.objects.remove(&source.reactor).expect("the reactor that was read");
                doc.objects.insert(source.reactor, taken);
                let put_back = saved(&mut doc, version, source.reactor).class_version;
                put_reactor(&mut doc, source.reactor, source.image, source.image);
                let replaced = saved(&mut doc, version, source.reactor).class_version;
                println!("{version:?}, {reading:?}: read 2, put back {put_back}, another in its place {replaced}");
            }
        }
    }
}
