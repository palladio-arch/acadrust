//! A layer whose colour a caller changed keeps every other value that its
//! record states.
//!
//! A layer is a record of a table and not a drawn one. It is made anew at each
//! save, and has no colour, visibility or line weight with a number beside it
//! that a save could take from the drawn record it was read from. Its values
//! are read here from the bits of its record, in each format from AC1018 on
//! and in both ways of reading.
//!
//! The tests that wait are of values that a save still loses, each by a cause
//! of its own.

#[path = "support/dwg_records.rs"]
mod dwg_records;
#[path = "support/record_bits.rs"]
mod record_bits;

use acadrust::objects::{Material, ObjectType, PlaceHolder, VisualStyle};
use acadrust::tables::{AppId, Layer, LineType};
use acadrust::types::{Color, LineWeight, Transparency};
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, DxfVersion, Handle};
use dwg_records::{assert_none, read, with_records, write, Records, FORMATS, READINGS};
use record_bits::{extended_data, head, put_together, record_bits, reference, references, target, Bits};

const LAYER: u64 = 0x61110;
const NAME: &str = "Own layer";
const LINE_TYPE: u64 = 0x61120;
const MATERIAL: u64 = 0x61130;
const PLOT_STYLE: u64 = 0x61140;
const VISUAL_STYLE: u64 = 0x61150;

/// A layer's record, value by value.
#[derive(Debug, Clone, PartialEq)]
struct Stated {
    /// The data of the applications: the description, the transparency and
    /// another's.
    data: Vec<(u64, Vec<u8>)>,
    owner: u64,
    reactors: Vec<u64>,
    dictionary: Option<u64>,
    in_store: bool,
    /// The bits of the name where it stands among the data.
    name: Vec<u8>,
    /// Before AC1021 the record says first whether something refers to it.
    first_flag: bool,
    resolved: u16,
    dependent: bool,
    /// Frozen, off, frozen in new viewports, locked and plotted.
    flags: u16,
    line_weight: u16,
    color: (u16, u32, u8),
    /// What the text's bits behind the values are.
    text: Vec<bool>,
    from_outside: u64,
    plot_style: u64,
    material: Option<u64>,
    line_type: u64,
    visual_style: Option<u64>,
}

/// The layer's record, with the bit place of its first flag.
fn stated(records: &Records) -> (Stated, usize) {
    let version = records.version;
    let (all, count) = record_bits(records, LAYER);
    let mut read = Bits::new(&all, 0);
    let (_, end) = head(&mut read, version, count);
    let all_references = references(&all, end);
    let mut handles = all_references.iter().map(|bits| target(LAYER, bits));
    let mut next = || handles.next().expect("a reference");
    assert_eq!(read.reference().1, LAYER);
    let data = extended_data(&mut read);
    let owner = next();
    let reactors = (0..read.bit_long()).map(|_| next()).collect();
    let dictionary = (!read.bit()).then(&mut next);
    let in_store = version >= DxfVersion::AC1027 && read.bit();
    let is_wide = version >= DxfVersion::AC1021;
    let name = if is_wide {
        Vec::new()
    } else {
        let length = read.bit_short();
        read.bytes(usize::from(length))
    };
    let first_flag_at = read.at;
    let first_flag = !is_wide && read.bit();
    let resolved = read.bit_short();
    let dependent = !is_wide && read.bit();
    let values = read.bit_short();
    let color = (read.bit_short(), read.bit_long(), read.byte());
    let stated = Stated {
        data,
        owner,
        reactors,
        dictionary,
        in_store,
        name,
        first_flag,
        resolved,
        dependent,
        flags: values & !(0x1f << 5),
        line_weight: values >> 5 & 0x1f,
        color,
        text: all[read.at..end].to_vec(),
        from_outside: next(),
        plot_style: next(),
        material: is_wide.then(&mut next),
        line_type: next(),
        visual_style: (version >= DxfVersion::AC1027).then(&mut next),
    };
    (stated, first_flag_at)
}

/// A drawing with the layer. Its record states the first flag and a visual
/// style, where the format has these.
fn source(version: DxfVersion) -> Vec<u8> {
    let mut doc = CadDocument::with_version(version);
    // Objects and table records that are put in with a handle of their own are
    // not counted. The document gives out its handles above all of these.
    doc.header.handle_seed = 0x80000;
    let mut line_type = LineType::new("Own line");
    line_type.handle = Handle::new(LINE_TYPE);
    doc.line_types.add(line_type).unwrap();
    let mut application = AppId::new("OWN_DATA");
    application.handle = doc.allocate_handle();
    doc.app_ids.add(application).unwrap();

    let holder = doc.ensure_subdictionary("OWN_OBJECTS");
    let mut style = PlaceHolder::new();
    (style.handle, style.owner) = (Handle::new(PLOT_STYLE), holder);
    let mut objects = vec![("PLOT", PLOT_STYLE, ObjectType::PlaceHolder(style))];
    if version >= DxfVersion::AC1021 {
        let mut material = Material::new();
        material.name = "Own".into();
        (material.handle, material.owner) = (Handle::new(MATERIAL), holder);
        objects.push(("MATERIAL", MATERIAL, ObjectType::Material(Box::new(material))));
    }
    if version >= DxfVersion::AC1027 {
        let mut style = VisualStyle::new();
        style.description = "Own".into();
        (style.handle, style.owner) = (Handle::new(VISUAL_STYLE), holder);
        objects.push(("VISUAL", VISUAL_STYLE, ObjectType::VisualStyle(style)));
    }
    for (name, handle, object) in objects {
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get_mut(&holder) else { panic!("dictionary") };
        entries.add_entry(name, Handle::new(handle));
        doc.objects.insert(Handle::new(handle), object);
    }

    let mut layer = Layer::new(NAME);
    layer.handle = Handle::new(LAYER);
    layer.color = Color::Index(3);
    layer.line_type = "Own line".into();
    layer.line_weight = LineWeight::W0_50;
    layer.description = "What the layer is for".into();
    layer.transparency = Transparency::new(77);
    layer.plotstyle_handle = Handle::new(PLOT_STYLE);
    if version >= DxfVersion::AC1021 {
        layer.material = Handle::new(MATERIAL);
    }
    layer.flags.locked = true;
    layer.is_plottable = false;
    doc.layers.add(layer).unwrap();
    let mut own = ExtendedDataRecord::new("OWN_DATA");
    own.add_value(XDataValue::Integer16(42));
    doc.set_object_xdata_record(Handle::new(LAYER), own);

    let made = write(&doc);
    let records = Records::of(&made);
    let (common, first_flag_at) = stated(&records);
    assert_eq!((common.line_weight, common.first_flag), (11, false), "{version:?}: the made drawing");
    let (mut all, count) = record_bits(&records, LAYER);
    let mut read = Bits::new(&all, 0);
    let (_, end) = head(&mut read, version, count);
    let mut all_references = references(&all, end);
    if version >= DxfVersion::AC1027 {
        *all_references.last_mut().expect("a reference") = reference(5, VISUAL_STYLE);
    }
    all.truncate(end);
    let mut size_at = None;
    if version < DxfVersion::AC1024 {
        // The size stands behind the kind.
        let mut kind = Bits::new(&all, 0);
        kind.bit_short();
        size_at = Some(kind.at);
    }
    if version < DxfVersion::AC1021 {
        all[first_flag_at] = true;
    }
    let file = with_records(&made, &[(LAYER, put_together(version, all, size_at, &all_references))]);
    let stated = stated(&Records::of(&file)).0;
    assert_eq!((stated.line_weight, stated.first_flag), (11, version < DxfVersion::AC1021), "{version:?}: the source");
    assert_eq!(stated.visual_style, (version >= DxfVersion::AC1027).then_some(VISUAL_STYLE), "{version:?}");
    assert_eq!((stated.plot_style, stated.line_type), (PLOT_STYLE, LINE_TYPE), "{version:?}");
    assert_eq!(stated.data.len(), 3, "{version:?}: the description, the transparency and another application's data");
    file
}

/// The layer given another colour: its record states the rest as the source's
/// does, but for what `compared` leaves out of both.
fn check(from: DxfVersion, to: DxfVersion, compared: impl Fn(&mut Stated)) {
    let mut wrong = Vec::new();
    for version in FORMATS.into_iter().filter(|version| (from..=to).contains(version)) {
        let file = source(version);
        let mut wanted = stated(&Records::of(&file)).0;
        for reading in READINGS {
            let mut doc = read(&file, reading);
            doc.layers.get_mut(NAME).expect("the layer is in the document").color = Color::Index(1);
            let mut has = stated(&Records::of(&write(&doc))).0;
            assert_eq!(has.color, (0, 0xc300_0001, 0), "{version:?} {reading:?}: the caller's colour");
            wanted.color = has.color;
            compared(&mut wanted);
            compared(&mut has);
            if has != wanted {
                let shown = |stated: &Stated| (stated.first_flag, stated.visual_style);
                wrong.push(format!(
                    "{version:?} {reading:?}: the first flag and the visual style are {:X?} and not {:X?}; {has:X?} and not {wanted:X?}",
                    shown(&has),
                    shown(&wanted)
                ));
            }
        }
    }
    assert_none(&wrong);
}

/// The description, the transparency's number and another application's data,
/// the plot style, the material, the line type, the line weight and the flags.
/// This passes today. It leaves out what the tests below wait for.
#[test]
fn a_layer_with_another_colour_keeps_its_description_and_its_plot_style() {
    check(DxfVersion::AC1018, DxfVersion::AC1032, |stated| {
        stated.first_flag = false;
        stated.visual_style = None;
    });
}

/// Today the flag is cleared.
#[test]
#[ignore = "waits for the change that table_record_flag_as_read tests"]
fn a_layer_with_another_colour_keeps_its_first_flag() {
    check(DxfVersion::AC1018, DxfVersion::AC1018, |_| {});
}

/// Today the reference leads to nothing.
#[test]
#[ignore = "waits for the change that layer_visual_style_reference tests"]
fn a_layer_with_another_colour_keeps_its_visual_style() {
    check(DxfVersion::AC1027, DxfVersion::AC1032, |_| {});
}

/// The word beside a layer's true colour is 0, for a layer that is new and for
/// one whose colour a caller set. AutoCAD writes it so for layers, other than
/// for drawn records, which have the nearest index there. This passes today,
/// and fails where a layer gets an index too.
#[test]
fn control_a_layer_states_0_beside_a_true_colour() {
    let mut wrong = Vec::new();
    for version in FORMATS {
        let file = source(version);
        for (r, g, b) in [(200, 100, 50), (255, 0, 0), (35, 35, 0)] {
            let color = Color::Rgb { r, g, b };
            let wanted = (0, u32::from_be_bytes([0xc2, r, g, b]), 0);
            let mut hold = |what: &str, doc: &CadDocument| {
                let states = stated(&Records::of(&write(doc))).0.color;
                if states != wanted {
                    wrong.push(format!("{version:?}, {what}: it states {states:X?} and not {wanted:X?}"));
                }
            };
            let mut doc = CadDocument::with_version(version);
            doc.header.handle_seed = 0x80000;
            let mut layer = Layer::new(NAME);
            layer.handle = Handle::new(LAYER);
            layer.color = color;
            doc.layers.add(layer).unwrap();
            hold("a new layer", &doc);
            for reading in READINGS {
                let mut doc = read(&file, reading);
                doc.layers.get_mut(NAME).expect("the layer").color = color;
                hold(&format!("{reading:?}, a caller's colour"), &doc);
            }
        }
    }
    assert_none(&wrong);
}
