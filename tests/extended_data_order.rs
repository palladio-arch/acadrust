//! An object's extended data is a list of applications, each with its own
//! values. These tests check the order the library gives the applications back
//! in when it reads a DWG and writes it again.

use std::io::Cursor;

use acadrust::tables::{AppId, DimStyle, Layer, TextStyle};
use acadrust::types::{Handle, Transparency};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DwgReader, DwgWriter, DxfVersion};

const ANNOTATIVE: &str = "AcadAnnotative";
const TYPEFACE: &str = "ACAD";
const DESCRIPTION: &str = "AcAecLayerStandard";
const TRANSPARENCY: &str = "AcCmTransparency";
const VENDOR: &str = "AARDVARK";
const STYLE_NAME: &str = "EedStyle";
const LAYER_NAME: &str = "EedLayer";
const FONT_FLAGS: i32 = 0x0300_0022;
const LAYER_ALPHA: Transparency = Transparency::T_50;
const LAYER_DESCRIPTION: &str = "Layer with extended data";
const VERSIONS: [DxfVersion; 2] = [DxfVersion::AC1021, DxfVersion::AC1032];

const FIXTURE_ORDER: [&str; 3] = [ANNOTATIVE, "ACAD_DSTYLE_DIMJAG", "ACAD_DSTYLE_DIMTALN"];
const DIMASSOC: (&str, &[u8]) = (
    "dimassoc-perpendicular.dwg",
    include_bytes!("fixtures/associative/dimassoc-perpendicular.dwg"),
);
const POINT: (&str, &[u8]) = (
    "dynamic-blocks/point.dwg",
    include_bytes!("fixtures/dynamic-blocks/point.dwg"),
);
const ANNOTATIVE_2018: (&str, &[u8]) = (
    "annotative_2018.dwg",
    include_bytes!("fixtures/issue177/annotative_2018.dwg"),
);

fn read_dwg(bytes: &[u8]) -> CadDocument {
    DwgReader::from_stream(Cursor::new(bytes))
        .read()
        .expect("read DWG")
}

fn roundtrip(document: &CadDocument) -> CadDocument {
    read_dwg(&DwgWriter::write_to_vec(document).expect("write DWG"))
}

fn records(document: &CadDocument, handle: Handle) -> &[ExtendedDataRecord] {
    document
        .object_xdata(handle)
        .map_or(&[], |data| data.records())
}

fn applications(records: &[ExtendedDataRecord]) -> Vec<&str> {
    records.iter().map(|r| r.application_name.as_str()).collect()
}

fn assert_same_order(before: &[ExtendedDataRecord], after: &[ExtendedDataRecord], case: &str) {
    assert_eq!(
        applications(after),
        applications(before),
        "{case}: application order changed (after vs. before)"
    );
}

fn assert_same_values(before: &[ExtendedDataRecord], after: &[ExtendedDataRecord], case: &str) {
    fn by_name(records: &[ExtendedDataRecord]) -> Vec<&ExtendedDataRecord> {
        let mut sorted: Vec<_> = records.iter().collect();
        sorted.sort_unstable_by_key(|record| &record.application_name);
        sorted
    }
    assert_eq!(
        by_name(after),
        by_name(before),
        "{case}: application records changed (ignoring application order)"
    );
}

fn check_fixture(
    fixture: (&str, &[u8]),
    check: fn(&[ExtendedDataRecord], &[ExtendedDataRecord], &str),
) {
    let (drawing, bytes) = fixture;
    let source = read_dwg(bytes);
    let style = source
        .dim_styles
        .iter()
        .find(|style| applications(records(&source, style.handle)) == FIXTURE_ORDER)
        .unwrap_or_else(|| panic!("{drawing}: dimension style with {FIXTURE_ORDER:?} not found"));
    let saved = roundtrip(&source);
    let saved_style = saved
        .dim_styles
        .get(&style.name)
        .expect("saved dimension style");
    check(
        records(&source, style.handle),
        records(&saved, saved_style.handle),
        drawing,
    );
}

#[test]
fn dimassoc_perpendicular_keeps_application_order() {
    check_fixture(DIMASSOC, assert_same_order);
}

#[test]
fn dynamic_blocks_point_keeps_application_order() {
    check_fixture(POINT, assert_same_order);
}

#[test]
fn annotative_2018_keeps_application_order() {
    check_fixture(ANNOTATIVE_2018, assert_same_order);
}

#[test]
fn fixture_dimension_styles_keep_exact_values() {
    for fixture in [DIMASSOC, POINT, ANNOTATIVE_2018] {
        check_fixture(fixture, assert_same_values);
    }
}

fn register(document: &mut CadDocument, name: &str) {
    let mut app = AppId::new(name);
    app.handle = document.allocate_handle();
    document.app_ids.add(app).unwrap();
}

fn attach(document: &mut CadDocument, handle: Handle, app: &str, values: Vec<XDataValue>) {
    let mut record = ExtendedDataRecord::new(app);
    record.values = values;
    document.set_object_xdata_record(handle, record);
}

fn attach_vendor(document: &mut CadDocument, handle: Handle, app: &str, value: i16) {
    attach(
        document,
        handle,
        app,
        vec![XDataValue::Integer16(value), XDataValue::String(app.into())],
    );
}

// The APPID writer strips '?' from names. Use it to write ordinary records in
// the chosen order without the first write treating them as modeled records.
// The resulting DWG names the canonical applications, so reading it sets the
// modeled fields and the next write exercises the mixed raw/modeled path.
fn attach_for_source(
    document: &mut CadDocument,
    handle: Handle,
    app: &str,
    values: Vec<XDataValue>,
) {
    let mut registration = document
        .app_ids
        .remove(app)
        .expect("default application ID");
    registration.name.push('?');
    attach(document, handle, &registration.name, values);
    document.app_ids.add(registration).unwrap();
}

fn annotation_values() -> Vec<XDataValue> {
    vec![
        XDataValue::String("AnnotativeData".into()),
        XDataValue::ControlString("{".into()),
        XDataValue::Integer16(1),
        XDataValue::Integer16(1),
        XDataValue::ControlString("}".into()),
        XDataValue::Real(3.25),
    ]
}

#[derive(Clone, Copy, Debug)]
enum RecordKind {
    DimensionStyle,
    TextStyle,
    Layer,
}

impl RecordKind {
    fn handle(self, document: &CadDocument) -> Handle {
        match self {
            Self::DimensionStyle => document.dim_styles.get(STYLE_NAME).unwrap().handle,
            Self::TextStyle => document.text_styles.get(STYLE_NAME).unwrap().handle,
            Self::Layer => document.layers.get(LAYER_NAME).unwrap().handle,
        }
    }

    fn source(self, version: DxfVersion) -> CadDocument {
        let mut seed = CadDocument::with_version(version);
        register(&mut seed, VENDOR);
        let handle = seed.allocate_handle();
        let expected_order: &[&str] = match self {
            Self::DimensionStyle => {
                let mut style = DimStyle::new(STYLE_NAME);
                style.handle = handle;
                seed.dim_styles.add(style).unwrap();
                attach_for_source(&mut seed, handle, ANNOTATIVE, annotation_values());
                &[ANNOTATIVE, VENDOR]
            }
            Self::TextStyle => {
                let mut style = TextStyle::new(STYLE_NAME);
                style.handle = handle;
                seed.text_styles.add(style).unwrap();
                attach(
                    &mut seed,
                    handle,
                    TYPEFACE,
                    vec![
                        XDataValue::String("Arial".into()),
                        XDataValue::Integer32(FONT_FLAGS),
                        XDataValue::Real(5.25),
                    ],
                );
                &[TYPEFACE, VENDOR]
            }
            Self::Layer => {
                let mut layer = Layer::new(LAYER_NAME);
                layer.handle = handle;
                seed.layers.add(layer).unwrap();
                attach_for_source(
                    &mut seed,
                    handle,
                    DESCRIPTION,
                    vec![
                        XDataValue::String(String::new()),
                        XDataValue::String(LAYER_DESCRIPTION.into()),
                        XDataValue::Real(7.25),
                    ],
                );
                attach_for_source(
                    &mut seed,
                    handle,
                    TRANSPARENCY,
                    vec![
                        XDataValue::Integer32(LAYER_ALPHA.to_dxf_value()),
                        XDataValue::Real(9.25),
                    ],
                );
                &[DESCRIPTION, TRANSPARENCY, VENDOR]
            }
        };
        attach_vendor(&mut seed, handle, VENDOR, 17);
        let source = roundtrip(&seed);
        assert_eq!(
            applications(records(&source, self.handle(&source))),
            expected_order,
            "{version:?} {self:?}: source order"
        );
        match self {
            Self::DimensionStyle => assert!(source.dim_styles.get(STYLE_NAME).unwrap().annotative),
            Self::TextStyle => {
                let style = source.text_styles.get(STYLE_NAME).unwrap();
                assert_eq!(style.true_type_font, "Arial");
                assert_eq!(style.true_type_font_flags, FONT_FLAGS);
            }
            Self::Layer => {
                let layer = source.layers.get(LAYER_NAME).unwrap();
                assert_eq!(layer.description, LAYER_DESCRIPTION);
                assert_eq!(layer.transparency, LAYER_ALPHA);
            }
        }
        source
    }

    fn check(
        self,
        version: DxfVersion,
        check: fn(&[ExtendedDataRecord], &[ExtendedDataRecord], &str),
    ) {
        let source = self.source(version);
        let saved = roundtrip(&source);
        check(
            records(&source, self.handle(&source)),
            records(&saved, self.handle(&saved)),
            &format!("{version:?} {self:?}"),
        );
    }
}

#[test]
fn ac1021_dimension_style_keeps_application_order() {
    RecordKind::DimensionStyle.check(DxfVersion::AC1021, assert_same_order);
}

#[test]
fn ac1032_dimension_style_keeps_application_order() {
    RecordKind::DimensionStyle.check(DxfVersion::AC1032, assert_same_order);
}

#[test]
fn ac1021_text_style_keeps_application_order() {
    RecordKind::TextStyle.check(DxfVersion::AC1021, assert_same_order);
}

#[test]
fn ac1032_text_style_keeps_application_order() {
    RecordKind::TextStyle.check(DxfVersion::AC1032, assert_same_order);
}

#[test]
fn ac1021_layer_keeps_application_order() {
    RecordKind::Layer.check(DxfVersion::AC1021, assert_same_order);
}

#[test]
fn ac1032_layer_keeps_application_order() {
    RecordKind::Layer.check(DxfVersion::AC1032, assert_same_order);
}

#[test]
fn generated_sources_keep_exact_values() {
    for version in VERSIONS {
        for kind in [
            RecordKind::DimensionStyle,
            RecordKind::TextStyle,
            RecordKind::Layer,
        ] {
            kind.check(version, assert_same_values);
        }
    }
}

#[test]
fn a_single_application_keeps_its_record() {
    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        register(&mut seed, VENDOR);
        let handle = seed.layers.get("0").unwrap().handle;
        attach_vendor(&mut seed, handle, VENDOR, 17);
        let source = roundtrip(&seed);
        let saved = roundtrip(&source);
        let before = records(&source, source.layers.get("0").unwrap().handle);
        assert_eq!(applications(before), [VENDOR]);
        assert_eq!(
            records(&saved, saved.layers.get("0").unwrap().handle),
            before,
            "{version:?}: single application record"
        );
    }
}

#[test]
fn a_new_application_follows_the_applications_read_from_dwg() {
    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        for app in [VENDOR, "ZEBRA", "MIDDLE"] {
            register(&mut seed, app);
        }
        let handle = seed.layers.get("0").unwrap().handle;
        attach_vendor(&mut seed, handle, "ZEBRA", 31);
        attach_vendor(&mut seed, handle, "MIDDLE", 47);
        let mut source = roundtrip(&seed);
        let handle = source.layers.get("0").unwrap().handle;
        assert_eq!(applications(records(&source, handle)), ["ZEBRA", "MIDDLE"]);
        attach_vendor(&mut source, handle, VENDOR, 17);
        let saved = roundtrip(&source);
        let after = records(&saved, saved.layers.get("0").unwrap().handle);
        assert_eq!(
            applications(after),
            ["ZEBRA", "MIDDLE", VENDOR],
            "{version:?}: new application must follow the two source records"
        );
        assert_eq!(after, records(&source, handle));
    }
}

#[test]
fn first_write_keeps_explicit_applications_ahead_of_the_modeled_record() {
    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        register(&mut seed, VENDOR);
        register(&mut seed, "ZEBRA");
        let mut style = DimStyle::new(STYLE_NAME);
        style.handle = seed.allocate_handle();
        style.annotative = true;
        let handle = style.handle;
        seed.dim_styles.add(style).unwrap();
        attach_vendor(&mut seed, handle, "ZEBRA", 31);
        attach_vendor(&mut seed, handle, VENDOR, 17);
        let saved = roundtrip(&seed);
        assert_eq!(
            applications(records(&saved, RecordKind::DimensionStyle.handle(&saved))),
            ["ZEBRA", VENDOR, ANNOTATIVE],
            "{version:?}: first write"
        );
    }
}

fn dimension_source_in_order(version: DxfVersion, order: [&str; 3]) -> CadDocument {
    let mut seed = CadDocument::with_version(version);
    register(&mut seed, VENDOR);
    register(&mut seed, "ZEBRA");
    let mut style = DimStyle::new(STYLE_NAME);
    style.handle = seed.allocate_handle();
    let handle = style.handle;
    seed.dim_styles.add(style).unwrap();
    for app in order {
        if app == ANNOTATIVE {
            attach_for_source(&mut seed, handle, app, annotation_values());
        } else {
            attach_vendor(&mut seed, handle, app, 17);
        }
    }
    let source = roundtrip(&seed);
    let style = source.dim_styles.get(STYLE_NAME).unwrap();
    assert!(style.annotative, "{version:?}: source style is annotative");
    assert_eq!(
        applications(records(&source, style.handle)),
        order,
        "{version:?}: source order"
    );
    source
}

fn check_modeled_application_in_the_middle(version: DxfVersion) {
    let kind = RecordKind::DimensionStyle;
    let source = dimension_source_in_order(version, ["ZEBRA", ANNOTATIVE, VENDOR]);
    let saved = roundtrip(&source);
    assert_same_order(
        records(&source, kind.handle(&source)),
        records(&saved, kind.handle(&saved)),
        &format!("{version:?} dimension style with modeled application in the middle"),
    );
}

#[test]
fn ac1021_modeled_application_keeps_its_place_between_ordinary_applications() {
    check_modeled_application_in_the_middle(DxfVersion::AC1021);
}

#[test]
fn ac1032_modeled_application_keeps_its_place_between_ordinary_applications() {
    check_modeled_application_in_the_middle(DxfVersion::AC1032);
}

#[test]
fn a_modeled_application_read_last_stays_last() {
    for version in VERSIONS {
        let kind = RecordKind::DimensionStyle;
        let source = dimension_source_in_order(version, ["ZEBRA", VENDOR, ANNOTATIVE]);
        let saved = roundtrip(&source);
        assert_eq!(
            records(&saved, kind.handle(&saved)),
            records(&source, kind.handle(&source)),
            "{version:?}: modeled application read last"
        );
    }
}

fn check_first_write_with_explicit_annotation(mut document: CadDocument, case: &str) {
    register(&mut document, VENDOR);
    let mut style = DimStyle::new(STYLE_NAME);
    style.handle = document.allocate_handle();
    style.annotative = true;
    let handle = style.handle;
    document.dim_styles.add(style).unwrap();
    attach(&mut document, handle, ANNOTATIVE, annotation_values());
    attach_vendor(&mut document, handle, VENDOR, 17);
    let saved = roundtrip(&document);
    assert_eq!(
        applications(records(&saved, RecordKind::DimensionStyle.handle(&saved))),
        [VENDOR, ANNOTATIVE],
        "{case}: first write of a style with an explicit annotative record"
    );
}

#[test]
fn first_write_places_an_explicit_annotative_record_after_ordinary_applications() {
    for version in VERSIONS {
        check_first_write_with_explicit_annotation(
            CadDocument::with_version(version),
            &format!("new {version:?} drawing"),
        );
    }
}

#[test]
fn first_write_of_a_new_style_in_a_read_drawing_keeps_today_order() {
    let (drawing, bytes) = ANNOTATIVE_2018;
    check_first_write_with_explicit_annotation(read_dwg(bytes), drawing);
}

#[test]
fn first_write_places_a_new_text_styles_annotative_mark_before_its_typeface() {
    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        let mut style = TextStyle::with_truetype(STYLE_NAME, "Arial");
        style.handle = seed.allocate_handle();
        style.annotative = true;
        seed.text_styles.add(style).unwrap();
        let saved = roundtrip(&seed);
        assert_eq!(
            applications(records(&saved, RecordKind::TextStyle.handle(&saved))),
            [ANNOTATIVE, TYPEFACE],
            "{version:?}: first write of an annotative text style with a typeface"
        );
    }
}

#[test]
fn first_write_places_layer_transparency_before_description() {
    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        let mut layer = Layer::new(LAYER_NAME);
        layer.handle = seed.allocate_handle();
        layer.transparency = LAYER_ALPHA;
        layer.description = LAYER_DESCRIPTION.into();
        seed.layers.add(layer).unwrap();
        let saved = roundtrip(&seed);
        assert_eq!(
            applications(records(&saved, RecordKind::Layer.handle(&saved))),
            [TRANSPARENCY, DESCRIPTION],
            "{version:?}: first write with two modeled layer applications"
        );
    }
}

fn layer_source_with_three_applications(version: DxfVersion) -> CadDocument {
    let mut seed = CadDocument::with_version(version);
    for app in [VENDOR, "ZEBRA", "MIDDLE"] {
        register(&mut seed, app);
    }
    let handle = seed.layers.get("0").unwrap().handle;
    attach_vendor(&mut seed, handle, "ZEBRA", 31);
    attach_vendor(&mut seed, handle, "MIDDLE", 47);
    attach_vendor(&mut seed, handle, VENDOR, 17);
    let source = roundtrip(&seed);
    assert_eq!(
        applications(records(&source, source.layers.get("0").unwrap().handle)),
        ["ZEBRA", "MIDDLE", VENDOR],
        "{version:?}: source order"
    );
    source
}

fn check_edited_application_keeps_its_place_and_new_value(version: DxfVersion) {
    let mut source = layer_source_with_three_applications(version);
    let handle = source.layers.get("0").unwrap().handle;
    let new_values = [
        XDataValue::String("updated".into()),
        XDataValue::Integer16(61),
    ];
    attach(&mut source, handle, "MIDDLE", new_values.to_vec());
    let before = records(&source, handle);
    assert_eq!(
        applications(before),
        ["ZEBRA", "MIDDLE", VENDOR],
        "{version:?}: edited source order"
    );

    let saved = roundtrip(&source);
    let after = records(&saved, saved.layers.get("0").unwrap().handle);
    let case = format!("{version:?} layer with an edited middle application");
    assert_eq!(
        after
            .iter()
            .find(|r| r.application_name == "MIDDLE")
            .map(|r| r.values.as_slice()),
        Some(new_values.as_slice()),
        "{case}: the saved values must reflect the edit"
    );
    assert_same_order(before, after, &case);
}

#[test]
fn ac1021_edited_application_keeps_its_original_place_and_new_value() {
    check_edited_application_keeps_its_place_and_new_value(DxfVersion::AC1021);
}

#[test]
fn ac1032_edited_application_keeps_its_original_place_and_new_value() {
    check_edited_application_keeps_its_place_and_new_value(DxfVersion::AC1032);
}

#[test]
fn an_application_without_a_decoded_record_keeps_its_place_and_values() {
    for version in VERSIONS {
        let mut source = layer_source_with_three_applications(version);
        let handle = source.layers.get("0").unwrap().handle;
        let before = records(&source, handle).to_vec();
        // Remove only the decoded copy; this leaves the block read from DWG.
        source
            .object_xdata
            .get_mut(&handle)
            .unwrap()
            .remove_record("MIDDLE")
            .unwrap();
        let saved = roundtrip(&source);
        let after = records(&saved, saved.layers.get("0").unwrap().handle);
        let case = format!("{version:?} layer with an application kept only as DWG bytes");
        assert_same_order(&before, after, &case);
        assert_eq!(after, before, "{case}: saved application values");
    }
}

fn check_added_application_keeps_the_raw_source_order(version: DxfVersion) {
    let mut source = dimension_source_in_order(version, ["ZEBRA", ANNOTATIVE, VENDOR]);
    let kind = RecordKind::DimensionStyle;
    let handle = kind.handle(&source);
    let mut expected = records(&source, handle).to_vec();
    source
        .object_xdata
        .get_mut(&handle)
        .unwrap()
        .remove_record(VENDOR)
        .unwrap();
    register(&mut source, "NEWAPP");
    attach_vendor(&mut source, handle, "NEWAPP", 29);
    expected.push(
        source
            .object_xdata(handle)
            .unwrap()
            .get_record("NEWAPP")
            .unwrap()
            .clone(),
    );
    let saved = roundtrip(&source);
    let after = records(&saved, kind.handle(&saved));
    let case = format!("{version:?}: ordinary application added to a style read from DWG");
    assert_same_order(&expected, after, &case);
    assert_eq!(after, expected, "{case}: saved application values");
}

#[test]
fn ac1021_added_application_does_not_disturb_raw_source_order() {
    check_added_application_keeps_the_raw_source_order(DxfVersion::AC1021);
}

#[test]
fn ac1032_added_application_does_not_disturb_raw_source_order() {
    check_added_application_keeps_the_raw_source_order(DxfVersion::AC1032);
}

fn dimension_source_with_zebra(version: DxfVersion) -> CadDocument {
    let mut seed = CadDocument::with_version(version);
    register(&mut seed, "ZEBRA");
    register(&mut seed, VENDOR);
    let mut style = DimStyle::new(STYLE_NAME);
    style.handle = seed.allocate_handle();
    let handle = style.handle;
    seed.dim_styles.add(style).unwrap();
    attach_vendor(&mut seed, handle, "ZEBRA", 31);
    let source = roundtrip(&seed);
    assert_eq!(
        applications(records(&source, RecordKind::DimensionStyle.handle(&source))),
        ["ZEBRA"],
        "{version:?}: source order"
    );
    source
}

fn check_new_applications_keep_the_order_they_were_added(version: DxfVersion) {
    let mut source = dimension_source_with_zebra(version);
    let kind = RecordKind::DimensionStyle;
    let handle = kind.handle(&source);
    source.dim_styles.get_mut(STYLE_NAME).unwrap().annotative = true;
    attach(&mut source, handle, ANNOTATIVE, annotation_values());
    attach_vendor(&mut source, handle, VENDOR, 17);
    let saved = roundtrip(&source);
    let after = records(&saved, kind.handle(&saved));
    let case = format!("{version:?}: two applications added to a style read from DWG");
    assert_eq!(applications(after), ["ZEBRA", ANNOTATIVE, VENDOR], "{case}");
    assert_same_values(records(&source, handle), after, &case);
}

#[test]
fn ac1021_applications_added_after_read_keep_the_order_they_were_added() {
    check_new_applications_keep_the_order_they_were_added(DxfVersion::AC1021);
}

#[test]
fn ac1032_applications_added_after_read_keep_the_order_they_were_added() {
    check_new_applications_keep_the_order_they_were_added(DxfVersion::AC1032);
}

#[test]
fn a_style_on_a_handle_with_an_empty_raw_entry_uses_decoded_order() {
    let mut source = dimension_source_with_zebra(DxfVersion::AC1032);
    let old_style = source.dim_styles.remove(STYLE_NAME).unwrap();
    let handle = old_style.handle;
    assert!(source.remove_object_xdata_record(handle, "ZEBRA"));
    let mut replacement = DimStyle::new(STYLE_NAME);
    replacement.handle = handle;
    replacement.annotative = true;
    source.dim_styles.add(replacement).unwrap();
    attach(&mut source, handle, ANNOTATIVE, annotation_values());
    attach_vendor(&mut source, handle, VENDOR, 17);

    let saved = roundtrip(&source);
    let after = records(&saved, RecordKind::DimensionStyle.handle(&saved));
    assert_eq!(
        applications(after),
        [ANNOTATIVE, VENDOR],
        "replacement style on a handle with an empty raw entry"
    );
}

#[test]
fn a_read_text_style_keeps_its_order_beside_an_application_held_only_as_bytes() {
    for version in VERSIONS {
        let kind = RecordKind::TextStyle;
        let mut source = kind.source(version);
        let handle = kind.handle(&source);
        let before = records(&source, handle).to_vec();
        // The style was read with its typeface first. Leave only the raw copy
        // of the other application, as for an undecoded block, but use a
        // payload the reread can expose for comparison.
        source
            .object_xdata
            .get_mut(&handle)
            .unwrap()
            .remove_record(VENDOR)
            .unwrap();

        let saved = roundtrip(&source);
        let after = records(&saved, kind.handle(&saved));
        let case = format!("{version:?}: typeface beside a raw-only application");
        assert_eq!(applications(after), [TYPEFACE, VENDOR], "{case}");
        assert_same_values(&before, after, &case);
    }
}

fn typeface_values() -> Vec<XDataValue> {
    vec![
        XDataValue::String("Arial".into()),
        XDataValue::Integer32(FONT_FLAGS),
    ]
}

fn text_style_source_in_order(version: DxfVersion, order: &[&str]) -> CadDocument {
    let mut seed = CadDocument::with_version(version);
    register(&mut seed, "ZEBRA");
    register(&mut seed, VENDOR);
    let mut style = TextStyle::new(STYLE_NAME);
    style.handle = seed.allocate_handle();
    let handle = style.handle;
    seed.text_styles.add(style).unwrap();
    for &app in order {
        match app {
            TYPEFACE => attach(&mut seed, handle, app, typeface_values()),
            ANNOTATIVE => attach_for_source(&mut seed, handle, app, annotation_values()),
            _ => attach_vendor(&mut seed, handle, app, 17),
        }
    }
    let source = roundtrip(&seed);
    assert_eq!(
        applications(records(&source, RecordKind::TextStyle.handle(&source))),
        order,
        "{version:?}: source text style order"
    );
    source
}

fn check_existing_typeface_order(
    version: DxfVersion,
    source_order: &[&str],
    changed_app: &str,
    expected_order: &[&str],
) {
    let kind = RecordKind::TextStyle;
    let mut source = text_style_source_in_order(version, source_order);
    let handle = kind.handle(&source);
    attach_vendor(&mut source, handle, changed_app, 29);
    let saved = roundtrip(&source);
    let after = records(&saved, kind.handle(&saved));
    let case = format!("{version:?} text style read as {source_order:?}, set {changed_app}");
    assert_eq!(applications(after), expected_order, "{case}");
    assert_same_values(records(&source, handle), after, &case);
}

fn add_typeface(document: &mut CadDocument) {
    let style = document.text_styles.get_mut(STYLE_NAME).unwrap();
    style.true_type_font = "Arial".into();
    style.true_type_font_flags = FONT_FLAGS;
    let handle = style.handle;
    attach(document, handle, TYPEFACE, typeface_values());
}

#[test]
fn a_new_text_style_in_a_read_drawing_writes_its_typeface_after_an_added_application() {
    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        register(&mut seed, VENDOR);
        let mut source = roundtrip(&seed);
        let mut style = TextStyle::new(STYLE_NAME);
        style.handle = source.allocate_handle();
        let handle = style.handle;
        source.text_styles.add(style).unwrap();
        // The style says its typeface both in its fields and in its data.
        add_typeface(&mut source);
        attach_vendor(&mut source, handle, VENDOR, 17);

        let saved = roundtrip(&source);
        let after = records(&saved, RecordKind::TextStyle.handle(&saved));
        let case = format!("{version:?}: new text style in a drawing read from DWG");
        assert_same_values(records(&source, handle), after, &case);
        assert_eq!(applications(after), [VENDOR, TYPEFACE], "{case}");
    }
}

fn check_added_typeface_order(version: DxfVersion, raw_only_application: bool) {
    let kind = RecordKind::TextStyle;
    let order: &[&str] = if raw_only_application {
        &[ANNOTATIVE, VENDOR]
    } else {
        &["ZEBRA"]
    };
    let mut source = text_style_source_in_order(version, order);
    let handle = kind.handle(&source);
    let mut expected = records(&source, handle).to_vec();
    if raw_only_application {
        source
            .object_xdata
            .get_mut(&handle)
            .unwrap()
            .remove_record(VENDOR)
            .unwrap();
    } else {
        attach_vendor(&mut source, handle, VENDOR, 29);
        expected.push(records(&source, handle).last().unwrap().clone());
    }
    add_typeface(&mut source);
    expected.push(records(&source, handle).last().unwrap().clone());
    let saved = roundtrip(&source);
    let after = records(&saved, kind.handle(&saved));
    let case = format!("{version:?} text style with a newly attached typeface");
    assert_same_order(&expected, after, &case);
    assert_eq!(after, expected, "{case}: saved application values");
}

macro_rules! typeface_order_tests {
    ($ac1021:ident, $ac1032:ident, $check:expr) => {
        #[test]
        fn $ac1021() {
            ($check)(DxfVersion::AC1021);
        }

        #[test]
        fn $ac1032() {
            ($check)(DxfVersion::AC1032);
        }
    };
}

typeface_order_tests!(
    ac1021_adding_an_application_keeps_a_lone_read_typeface_first,
    ac1032_adding_an_application_keeps_a_lone_read_typeface_first,
    |version| check_existing_typeface_order(version, &[TYPEFACE], VENDOR, &[TYPEFACE, VENDOR])
);
typeface_order_tests!(
    ac1021_editing_the_application_after_a_typeface_keeps_its_place,
    ac1032_editing_the_application_after_a_typeface_keeps_its_place,
    |version| check_existing_typeface_order(
        version,
        &[TYPEFACE, VENDOR],
        VENDOR,
        &[TYPEFACE, VENDOR],
    )
);
typeface_order_tests!(
    ac1021_editing_zebra_keeps_it_before_the_read_typeface,
    ac1032_editing_zebra_keeps_it_before_the_read_typeface,
    |version| check_existing_typeface_order(
        version,
        &[VENDOR, "ZEBRA", TYPEFACE],
        "ZEBRA",
        &[VENDOR, "ZEBRA", TYPEFACE],
    )
);
typeface_order_tests!(
    ac1021_editing_aardvark_keeps_it_before_the_read_typeface,
    ac1032_editing_aardvark_keeps_it_before_the_read_typeface,
    |version| check_existing_typeface_order(
        version,
        &["ZEBRA", VENDOR, TYPEFACE],
        VENDOR,
        &["ZEBRA", VENDOR, TYPEFACE],
    )
);
typeface_order_tests!(
    ac1021_new_typeface_follows_the_application_added_before_it,
    ac1032_new_typeface_follows_the_application_added_before_it,
    |version| check_added_typeface_order(version, false)
);
typeface_order_tests!(
    ac1021_new_typeface_keeps_the_read_raw_order,
    ac1032_new_typeface_keeps_the_read_raw_order,
    |version| check_added_typeface_order(version, true)
);

fn check_ac1018_block_units_order(order: &[&str], changed_app: &str) {
    const BLOCK: &str = "EedBlock";
    let mut seed = CadDocument::with_version(DxfVersion::AC1018);
    register(&mut seed, "ZEBRA");
    register(&mut seed, VENDOR);
    let mut block = acadrust::tables::BlockRecord::new(BLOCK);
    block.handle = seed.allocate_handle();
    let handle = block.handle;
    seed.block_records.add(block).unwrap();
    for &app in order {
        if app == "ACAD" {
            attach_for_source(
                &mut seed,
                handle,
                app,
                vec![
                    XDataValue::String("DesignCenter Data".into()),
                    XDataValue::ControlString("{".into()),
                    XDataValue::Integer16(1),
                    XDataValue::Integer16(4),
                    XDataValue::ControlString("}".into()),
                ],
            );
        } else {
            attach_vendor(&mut seed, handle, app, 17);
        }
    }
    let mut source = roundtrip(&seed);
    let block = source.block_records.get(BLOCK).unwrap();
    let handle = block.handle;
    assert_eq!(block.units, 4);
    assert_eq!(
        applications(records(&source, handle)),
        order,
        "source order"
    );
    attach_vendor(&mut source, handle, changed_app, 29);

    let saved = roundtrip(&source);
    let saved_block = saved.block_records.get(BLOCK).unwrap();
    let after = records(&saved, saved_block.handle);
    let case = format!("AC1018 block record read as {order:?}, edit {changed_app}");
    assert_eq!(applications(after), order, "{case}");
    assert_same_values(records(&source, handle), after, &case);
    assert_eq!(saved_block.units, 4, "{case}: saved units");
}

#[test]
fn ac1018_editing_the_application_after_block_units_keeps_its_place() {
    check_ac1018_block_units_order(&["ACAD", VENDOR], VENDOR);
}

#[test]
fn ac1018_editing_the_application_before_block_units_keeps_its_place() {
    check_ac1018_block_units_order(&[VENDOR, "ZEBRA", "ACAD"], "ZEBRA");
}

#[test]
fn raw_order_wins_when_shared_applications_disagree() {
    let mut source =
        dimension_source_in_order(DxfVersion::AC1032, ["ZEBRA", ANNOTATIVE, VENDOR]);
    let kind = RecordKind::DimensionStyle;
    let handle = kind.handle(&source);
    register(&mut source, "NEWAPP");
    attach_vendor(&mut source, handle, "NEWAPP", 29);
    let data = source.object_xdata.get_mut(&handle).unwrap();
    // Move the first two decoded records behind the last two, without
    // changing the raw slots that still hold the order read from DWG.
    for app in ["ZEBRA", ANNOTATIVE] {
        let record = data.remove_record(app).unwrap();
        data.add_record(record);
    }
    let saved = roundtrip(&source);
    let after = records(&saved, kind.handle(&saved));
    assert_eq!(
        applications(after),
        ["ZEBRA", ANNOTATIVE, VENDOR, "NEWAPP"],
        "a decoded-only application caught between reversed anchors belongs at the end"
    );
    assert_same_values(records(&source, handle), after, "reversed anchors");
}

const BLOCK_REP_TAG: &str = "AcDbBlockRepBTag";

fn evaluated_block_source(version: DxfVersion) -> (CadDocument, Handle) {
    use acadrust::objects::{BlockEvaluationGraph, DynamicBlockData, DynamicBlockObject, ObjectType};
    use acadrust::tables::BlockRecord;

    let mut seed = CadDocument::with_version(version);
    register(&mut seed, VENDOR);
    let mut record = BlockRecord::new("Dynamic");
    record.handle = seed.allocate_handle();
    let definition = record.handle;
    seed.block_records.add(record).unwrap();
    let dictionary = seed.ensure_extension_dictionary(definition);
    let mut graph = DynamicBlockObject::new("ACAD_EVALUATION_GRAPH", "AcDbEvalGraph");
    graph.handle = seed.allocate_handle();
    let graph_handle = graph.handle;
    graph.owner = dictionary;
    graph.data = DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default());
    seed.objects.insert(graph_handle, ObjectType::DynamicBlock(graph));
    let Some(ObjectType::Dictionary(dictionary)) = seed.objects.get_mut(&dictionary) else {
        panic!("dynamic block extension dictionary");
    };
    dictionary.entries.push(("ACAD_ENHANCEDBLOCK".into(), graph_handle));

    let source = roundtrip(&seed);
    let definition = source.block_records.get("Dynamic").unwrap().handle;
    assert!(source.is_dynamic_block(definition), "{version:?}: source dynamic definition");
    (source, definition)
}

fn put_evaluated_block_units(document: &mut CadDocument, handle: Handle) {
    document
        .block_records
        .iter_mut()
        .find(|record| record.handle == handle)
        .unwrap()
        .units = 4;
    attach(
        document,
        handle,
        "ACAD",
        vec![
            XDataValue::String("DesignCenter Data".into()),
            XDataValue::ControlString("{".into()),
            XDataValue::Integer16(1),
            XDataValue::Integer16(4),
            XDataValue::ControlString("}".into()),
        ],
    );
}

fn check_evaluated_block_applications(
    source: &CadDocument,
    block: Handle,
    definition: Handle,
    order: &[&str],
) {
    let saved = roundtrip(source);
    let record = saved.block_records.iter().find(|record| record.handle == block).unwrap();
    assert_eq!(
        applications(records(&saved, block)),
        order,
        "{:?}: evaluated block application order",
        source.version
    );
    assert_eq!(record.units, 4);
    assert_eq!(saved.dynamic_block_definition(block), Some(definition));
}

fn check_first_write_of_new_evaluated_block(version: DxfVersion) {
    let (mut source, definition) = evaluated_block_source(version);
    let block = source.create_evaluated_block(definition).unwrap();
    put_evaluated_block_units(&mut source, block);
    attach_vendor(&mut source, block, VENDOR, 31);
    check_evaluated_block_applications(&source, block, definition, &[BLOCK_REP_TAG, VENDOR, "ACAD"]);
}

#[test]
fn ac1018_new_evaluated_block_keeps_first_write_order_in_a_read_drawing() {
    check_first_write_of_new_evaluated_block(DxfVersion::AC1018);
}

#[test]
fn ac1015_new_evaluated_block_keeps_first_write_order_in_a_read_drawing() {
    check_first_write_of_new_evaluated_block(DxfVersion::AC1015);
}

#[test]
fn a_read_evaluated_block_keeps_its_order_with_an_added_application() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1018] {
        let (mut seed, definition) = evaluated_block_source(version);
        let block = seed.create_evaluated_block(definition).unwrap();
        put_evaluated_block_units(&mut seed, block);
        let mut source = roundtrip(&seed);
        assert_eq!(applications(records(&source, block)), [BLOCK_REP_TAG, "ACAD"]);
        put_evaluated_block_units(&mut source, block);
        attach_vendor(&mut source, block, VENDOR, 31);
        check_evaluated_block_applications(
            &source, block, definition, &[BLOCK_REP_TAG, "ACAD", VENDOR],
        );
    }
}

#[test]
fn copying_evaluated_block_metadata_does_not_copy_read_order_provenance() {
    let (mut seed, definition) = evaluated_block_source(DxfVersion::AC1018);
    let original = seed.create_evaluated_block(definition).unwrap();
    let mut source = roundtrip(&seed);
    assert_eq!(applications(records(&source, original)), [BLOCK_REP_TAG]);

    let mut target = acadrust::tables::BlockRecord::new("*U20");
    target.handle = source.allocate_handle();
    target.block_entity_handle = source.allocate_handle();
    target.block_end_handle = source.allocate_handle();
    target.flags.anonymous = true;
    let block = target.handle;
    source.block_records.add(target).unwrap();
    source.copy_evaluated_block_metadata(original, block).unwrap();
    put_evaluated_block_units(&mut source, block);
    attach_vendor(&mut source, block, VENDOR, 31);
    check_evaluated_block_applications(
        &source, block, definition, &[BLOCK_REP_TAG, VENDOR, "ACAD"],
    );
}

#[test]
fn copying_an_evaluated_block_with_the_same_units_does_not_copy_read_order() {
    for version in [DxfVersion::AC1015, DxfVersion::AC1018] {
        let (mut seed, definition) = evaluated_block_source(version);
        let original = seed.create_evaluated_block(definition).unwrap();
        put_evaluated_block_units(&mut seed, original);
        let mut source = roundtrip(&seed);
        assert_eq!(applications(records(&source, original)), [BLOCK_REP_TAG, "ACAD"]);

        let mut target = acadrust::tables::BlockRecord::new("*U20");
        target.handle = source.allocate_handle();
        target.block_entity_handle = source.allocate_handle();
        target.block_end_handle = source.allocate_handle();
        target.flags.anonymous = true;
        target.units = 4;
        let block = target.handle;
        source.block_records.add(target).unwrap();
        source.copy_evaluated_block_metadata(original, block).unwrap();
        attach_vendor(&mut source, block, VENDOR, 31);
        check_evaluated_block_applications(
            &source, block, definition, &[BLOCK_REP_TAG, VENDOR, "ACAD"],
        );
    }
}

#[test]
fn a_copy_of_a_drawn_entity_writes_changed_data_behind() {
    use acadrust::entities::{EntityType, Line};

    fn record(app: &str, value: i16) -> ExtendedDataRecord {
        let mut record = ExtendedDataRecord::new(app);
        record.add_value(XDataValue::Integer16(value));
        record
    }

    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        register(&mut seed, "ZEBRA");
        register(&mut seed, VENDOR);
        let mut line = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
        line.common.extended_data.add_record(record("ZEBRA", 31));
        line.common.extended_data.add_record(record(VENDOR, 47));
        let original = seed.add_entity(EntityType::Line(line)).unwrap();
        let file = DwgWriter::write_to_vec(&seed).expect("write DWG");
        let as_stored = DwgReader::from_stream(Cursor::new(&file)).with_stored_form().read();
        for (way, mut source) in [("ordinary", read_dwg(&file)), ("stored", as_stored.expect("read DWG"))] {
            let case = format!("{version:?}, {way} read");
            let data = |document: &CadDocument, handle: Handle| {
                document.get_entity(handle).unwrap().common().extended_data.records().to_vec()
            };
            assert_eq!(applications(&data(&source, original)), ["ZEBRA", VENDOR], "{case}");

            let mut copy = source.get_entity(original).unwrap().clone();
            copy.common_mut().handle = Handle::NULL;
            let copy = source.add_entity(copy).unwrap();
            for handle in [original, copy] {
                let entity = source.get_entity_mut(handle).unwrap();
                entity.common_mut().extended_data.upsert_record(record("ZEBRA", 61));
            }
            // As an undo puts back what was taken out.
            let taken_out = source.remove_entity_arc(original).unwrap();
            source.restore_entity_arc(taken_out).unwrap();

            let saved = roundtrip(&source);
            let changed = [record("ZEBRA", 61), record(VENDOR, 47)];
            assert_eq!(data(&saved, original), changed, "{case}: the line that was read");
            let after = data(&saved, copy);
            assert_same_values(&changed, &after, &format!("{case}: the copy"));
            assert_eq!(applications(&after), [VENDOR, "ZEBRA"], "{case}: the copy");
        }
    }
}

#[test]
fn a_new_field_writes_its_own_data_behind_the_documents() {
    use acadrust::classes::{DxfClass, ProxyFlags};
    use acadrust::objects::{Field, ObjectType};

    for version in VERSIONS {
        let mut seed = CadDocument::with_version(version);
        register(&mut seed, "ZEBRA");
        register(&mut seed, VENDOR);
        let mut source = roundtrip(&seed);
        let mut class = DxfClass::new("FIELD", "AcDbField");
        class.proxy_flags = ProxyFlags(1152);
        source.classes.add_or_update(class);
        let owner = source.header.named_objects_dict_handle;
        let mut field = Field { handle: source.allocate_handle(), owner, ..Default::default() };
        let handle = field.handle;
        let mut own = ExtendedDataRecord::new("ZEBRA");
        own.add_value(XDataValue::Integer16(31));
        field.xdata.add_record(own);
        source.objects.insert(handle, ObjectType::Field(Box::new(field)));
        let Some(ObjectType::Dictionary(dictionary)) = source.objects.get_mut(&owner) else {
            panic!("named object dictionary");
        };
        dictionary.add_entry("NEW_FIELD", handle);
        attach_vendor(&mut source, handle, VENDOR, 47);

        let saved = roundtrip(&source);
        let Some(ObjectType::Field(field)) = saved.objects.get(&handle) else {
            panic!("{version:?}: the FIELD is read back");
        };
        let after = field.xdata.records();
        assert_eq!(applications(after), [VENDOR, "ZEBRA"], "{version:?}: a new FIELD");
        assert_eq!(after[1].values, [XDataValue::Integer16(31)]);
    }
}

#[test]
fn a_copied_solid_history_node_keeps_first_write_order() {
    use acadrust::entities::{EntityType, solid3d::Solid3D};
    use acadrust::objects::{SolidHistoryBox, SolidHistoryNodeBase, SolidHistoryOperation};

    let mut seed = CadDocument::with_version(DxfVersion::AC1032);
    register(&mut seed, "ZEBRA");
    register(&mut seed, VENDOR);
    let solid = seed.add_entity(EntityType::Solid3D(Box::new(Solid3D::new()))).unwrap();
    let operation = SolidHistoryOperation::Box(Box::new(SolidHistoryBox {
        base: SolidHistoryNodeBase::new(1),
        length: 2.0,
        width: 3.0,
        height: 4.0,
        ..SolidHistoryBox::default()
    }));
    seed.create_solid_history(solid, operation).unwrap();
    let node = seed.solid_history_graph(solid).unwrap().nodes[0];
    attach_vendor(&mut seed, node, "ZEBRA", 31);
    attach_vendor(&mut seed, node, VENDOR, 47);
    let mut source = roundtrip(&seed);
    let node = source.solid_history_graph(solid).unwrap().nodes[0];
    assert_eq!(applications(records(&source, node)), ["ZEBRA", VENDOR]);

    let target = source.add_entity(EntityType::Solid3D(Box::new(Solid3D::new()))).unwrap();
    let copied = source.copy_solid_history(solid, target).unwrap().nodes[0];
    let mut edited = ExtendedDataRecord::new("ZEBRA");
    edited.add_value(XDataValue::Integer16(61));
    // Change the decoded copy alone so the writer must select fresh bytes
    // over the copied raw block, without discarding its ordering slot.
    source.object_xdata.get_mut(&copied).unwrap().upsert_record(edited);
    let saved = roundtrip(&source);
    let copied = saved.solid_history_graph(target).unwrap().nodes[0];
    let after = records(&saved, copied);
    assert_eq!(applications(after), [VENDOR, "ZEBRA"]);
    assert_eq!(after[1].values, [XDataValue::Integer16(61)]);
}

#[test]
fn a_shared_anchor_closes_a_gap_with_raw_only_records_first() {
    for version in VERSIONS {
        let mut source = dimension_source_in_order(version, ["ZEBRA", VENDOR, ANNOTATIVE]);
        let kind = RecordKind::DimensionStyle;
        let handle = kind.handle(&source);
        source.object_xdata.get_mut(&handle).unwrap().remove_record("ZEBRA").unwrap();
        attach_vendor(&mut source, handle, VENDOR, 29);
        let saved = roundtrip(&source);
        let after = records(&saved, kind.handle(&saved));
        assert_eq!(applications(after), ["ZEBRA", VENDOR, ANNOTATIVE]);
        assert_eq!(after[1].values[0], XDataValue::Integer16(29));
    }
}

#[test]
fn applications_made_from_fields_alone_follow_added_records_in_writer_order() {
    for version in VERSIONS {
        let mut source = text_style_source_in_order(version, &["ZEBRA"]);
        let kind = RecordKind::TextStyle;
        let handle = kind.handle(&source);
        attach_vendor(&mut source, handle, VENDOR, 29);
        let style = source.text_styles.get_mut(STYLE_NAME).unwrap();
        style.annotative = true;
        style.true_type_font = "Arial".into();
        style.true_type_font_flags = FONT_FLAGS;

        let saved = roundtrip(&source);
        let after = records(&saved, kind.handle(&saved));
        assert_eq!(applications(after), ["ZEBRA", VENDOR, ANNOTATIVE, TYPEFACE]);
    }
}
