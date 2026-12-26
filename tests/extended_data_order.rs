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
