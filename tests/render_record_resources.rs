//! Supplied resources are resolved by their owning drawing and record, and
//! repeated placements remain separate showings.
#![cfg(feature = "render")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;

use acadrust::entities::{AttributeEntity, EntityType, Insert, Line, RasterImage, Viewport, Wipeout};
use acadrust::objects::{ImageDefinition, ObjectType, RasterVariables};
use acadrust::render::{
    compile, compile_with, ArrayCell, ClipSense, ClipSource, CompileLimit, CompileOptions, DiagnosticKind, DisplaySpace,
    DrawingId, DrawingInput, InstanceKind, PictureMode, RecordId, ResourceKind, SheetOptions,
    SheetResources, Showing, ViewportProjection, XrefLimits,
};
use acadrust::tables::{LineType, LineTypeComplexContent, LineTypeComplexData, LineTypeElement, TableEntry, TextStyle};
use acadrust::types::{Color, Handle, Vector2, Vector3};
use acadrust::{BlockRecord, CadDocument, DxfWriter, Layer};

const ROOT: DrawingId = DrawingId(9);

#[derive(Default)]
struct Files<'a> {
    xrefs: HashMap<RecordId, DrawingId>,
    drawings: HashMap<DrawingId, DrawingInput<'a>>,
    images: HashMap<RecordId, &'a [u8]>,
    image_loads: RefCell<Vec<RecordId>>,
    loads: RefCell<Vec<DrawingId>>,
}

impl SheetResources for Files<'_> {
    fn xref(&self, record: RecordId) -> Option<DrawingId> {
        self.xrefs.get(&record).copied()
    }

    fn drawing(&self, id: DrawingId) -> Option<DrawingInput<'_>> {
        self.loads.borrow_mut().push(id);
        self.drawings.get(&id).copied()
    }

    fn image(&self, record: RecordId) -> Option<&[u8]> {
        self.image_loads.borrow_mut().push(record);
        self.images.get(&record).copied()
    }
}

fn settings<'a>(files: &'a Files<'_>) -> SheetOptions<'a> {
    SheetOptions { root: ROOT, resources: Some(files), ..Default::default() }
}

fn id(drawing: DrawingId, handle: Handle) -> RecordId {
    RecordId { drawing, handle }
}

fn root(handle: Handle) -> RecordId {
    id(ROOT, handle)
}

fn block(doc: &mut CadDocument, name: &str, xref: bool, unloaded: bool) -> Handle {
    let mut record = BlockRecord::new(name);
    let handle = doc.allocate_handle();
    record.set_handle(handle);
    if xref {
        record.xref_path = "parts/base.dwg".into();
        record.flags.is_xref = true;
        record.flags.is_xref_unloaded = unloaded;
    }
    doc.block_records.add(record).unwrap();
    handle
}

fn insert(doc: &mut CadDocument, name: &str, x: f64) -> Handle {
    doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, 0.0, 0.0)))))
        .unwrap()
}

fn line(doc: &mut CadDocument, layer: &str, y: f64) -> Handle {
    let mut line = Line::from_coords(0.0, y, 0.0, 1.0, y, 0.0);
    line.common.layer = layer.into();
    doc.add_entity(EntityType::Line(line)).unwrap()
}

fn image(doc: &mut CadDocument, path: &str, definition: Handle, x: f64) -> Handle {
    let mut image = RasterImage::new(path, Vector3::new(x, 0.0, 0.0), 2.0, 2.0);
    image.definition_handle = Some(definition);
    doc.add_entity(EntityType::RasterImage(Box::new(image))).unwrap()
}

fn image_definition(doc: &mut CadDocument, path: &str) -> Handle {
    let mut definition = ImageDefinition::with_dimensions(path, 2, 2);
    definition.handle = doc.allocate_handle();
    let handle = definition.handle;
    doc.objects.insert(handle, ObjectType::ImageDefinition(definition));
    handle
}

fn png(rgb: [u8; 3]) -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb(rgb)))
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

struct SavedImage(PathBuf);
impl Drop for SavedImage {
    fn drop(&mut self) {
        let _remove_error = std::fs::remove_file(&self.0);
    }
}

#[test]
fn supplied_image_definitions_override_an_existing_path_without_using_it_on_a_miss() {
    let temp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&temp).unwrap();
    let path = SavedImage(temp.join(format!("record-resources-{}.png", std::process::id())));
    std::fs::write(&path.0, png([0, 0, 255])).unwrap();
    let saved = path.0.to_str().unwrap();
    let mut doc = CadDocument::new();
    let red = image_definition(&mut doc, saved);
    let green = image_definition(&mut doc, saved);
    let missing = image_definition(&mut doc, saved);
    let first = image(&mut doc, saved, red, 0.0);
    let repeat = image(&mut doc, saved, red, 4.0);
    let Some(EntityType::RasterImage(repeated)) = doc.get_entity_mut(repeat) else { panic!("the repeated image"); };
    repeated.set_clip_rect(Vector2::new(-0.5, -0.5), Vector2::new(0.5, 0.5));
    let other = image(&mut doc, saved, green, 8.0);
    let absent = image(&mut doc, saved, missing, 12.0);
    let red_png = png([255, 0, 0]);
    let green_png = png([0, 255, 0]);
    let mut files = Files::default();
    files.images.insert(root(red), &red_png);
    files.images.insert(root(green), &green_png);
    let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
        pictures: PictureMode::Placements,
        ..settings(&files)
    }).unwrap();
    assert!(result.scene.pictures.is_empty());
    assert_eq!(result.pictures.len(), 4);
    assert!(files.image_loads.borrow().is_empty(), "geometry-only placements never fetch encoded resources");
    let picture = |handle| result.pictures.iter().find(|p| result.source(p.order).unwrap().object == root(handle)).unwrap();
    let a = picture(first);
    let b = picture(repeat);
    assert_eq!(a.definition, Some(root(red)));
    assert_eq!(a.appearance, b.appearance);
    assert_eq!(b.origin - a.origin, Vector3::new(4.0, 0.0, 0.0));
    assert!(a.clips.is_empty());
    assert_eq!(b.clips.len(), 1);
    assert_eq!(b.clips[0].source, ClipSource::Entity(root(repeat)));
    assert_eq!(b.clips[0].sense, ClipSense::KeepInside);
    assert_eq!(a.axis_x, Vector3::UNIT_X * 2.0);
    assert_eq!(a.axis_y, -Vector3::UNIT_Y * 2.0);
    assert_eq!(a.size, Vector2::new(2.0, 2.0));
    assert_eq!(picture(other).definition, Some(root(green)));
    assert_eq!(picture(absent).definition, Some(root(missing)));

    let triangles = compile_with(&doc, &CompileOptions::default(), &settings(&files)).unwrap();
    let triangle = |handle| triangles.scene.pictures.iter().find(|p| triangles.source(p.order).unwrap().object == root(handle)).unwrap();
    assert_eq!(&triangle(first).rgba[..4], &[255, 0, 0, 255]);
    assert_eq!(&triangle(other).rgba[..4], &[0, 255, 0, 255]);
    assert!(triangles.diagnostics.iter().any(|d| d.source.object == root(absent) && d.kind == DiagnosticKind::MissingResource { kind: ResourceKind::Image, record: root(missing) }));
}

#[test]
fn the_placement_appearance_matches_raster_triangles() {
    use acadrust::entities::ImageDisplayFlags;

    let mut doc = CadDocument::new();
    let valid = image_definition(&mut doc, "handed.png");
    let original = image(&mut doc, "handed.png", valid, 0.0);
    let adjusted = image(&mut doc, "handed.png", valid, 4.0);
    let Some(EntityType::RasterImage(placement)) = doc.get_entity_mut(original) else {
        panic!("original raster placement");
    };
    placement.flags.insert(ImageDisplayFlags::TRANSPARENCY_ON);
    let Some(EntityType::RasterImage(placement)) = doc.get_entity_mut(adjusted) else {
        panic!("adjusted raster placement");
    };
    placement.flags.remove(ImageDisplayFlags::TRANSPARENCY_ON);
    placement.brightness = 75;
    placement.contrast = 65;
    placement.fade = 25;
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(1, 1, image::Rgba([60, 90, 120, 77])))
        .write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    let mut files = Files::default();
    files.images.insert(root(valid), bytes.get_ref());
    let result = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
        pictures: PictureMode::Placements,
        ..settings(&files)
    }).unwrap();
    assert_eq!(result.pictures.len(), 2);
    let picture = |handle| result.pictures.iter().find(|p| result.source(p.order).unwrap().object == root(handle)).unwrap();
    let triangles = compile_with(&doc, &CompileOptions::default(), &settings(&files)).unwrap();
    for (placement, alpha, fade) in [(original, 77, 1.0), (adjusted, 255, 0.75)] {
        let mut rgba = [[60, 90, 120, 77]];
        let opacity = picture(placement).appearance.apply(&mut rgba);
        let triangle = triangles.scene.pictures.iter().find(|p| triangles.source(p.order).unwrap().object == root(placement)).unwrap();
        assert_eq!(triangle.rgba, rgba[0]);
        assert_eq!((rgba[0][3], opacity), (alpha, fade));
        assert_eq!(triangle.opacity, fade);
    }
}

#[test]
fn a_raster_boundary_through_pixel_centers_keeps_whole_pixels() {
    let temp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&temp).unwrap();
    let path = SavedImage(temp.join(format!("whole-pixels-{}.png", std::process::id())));
    let pixels = png([100, 20, 10]);
    std::fs::write(&path.0, &pixels).unwrap();
    let saved = path.0.to_str().unwrap();
    // The default boundary shows the whole image; the other one is the pixel
    // at the top left.
    for (corner, side) in [(1.5, 2.0), (0.5, 1.0)] {
        let mut doc = CadDocument::new();
        let definition = image_definition(&mut doc, saved);
        let handle = image(&mut doc, saved, definition, 0.0);
        let Some(EntityType::RasterImage(raster)) = doc.get_entity_mut(handle) else { panic!("raster"); };
        raster.set_clip_rect(Vector2::new(-0.5, -0.5), Vector2::new(corner, corner));
        let mut files = Files::default();
        files.images.insert(root(definition), &pixels);
        let bound = compile_with(&doc, &CompileOptions::default(), &settings(&files)).unwrap().scene;
        let low = 2.0 - side;
        for scene in [compile(&doc, &CompileOptions::default()), bound] {
            assert!(scene.pictures[0].triangles.iter().all(|p| p.x <= side + 1e-9 && p.y >= low - 1e-9));
            let area: f64 = scene.pictures[0].triangles.as_chunks::<3>().0.iter()
                .map(|&[a, b, c]| (b - a).cross(&(c - a)).length() * 0.5).sum();
            assert!((area - side * side).abs() < 1e-9, "textured area {area}");
        }
        let placed = compile_with(&doc, &CompileOptions::default(), &SheetOptions {
            pictures: PictureMode::Placements, ..settings(&Files::default())
        }).unwrap();
        assert_eq!(*placed.pictures[0].clips[0].polygon, [Vector2::new(0.0, low), Vector2::new(side, low),
            Vector2::new(side, 2.0), Vector2::new(0.0, 2.0)]);
    }
}

#[test]
fn a_raster_inverted_around_its_entire_extent_has_no_ink() {
    use acadrust::entities::ClipMode;
    let mut doc = CadDocument::new();
    let definition = image_definition(&mut doc, "crop.png");
    let handle = image(&mut doc, "crop.png", definition, 0.0);
    let Some(EntityType::RasterImage(raster)) = doc.get_entity_mut(handle) else { panic!("raster"); };
    raster.set_clip_rect(Vector2::new(-0.5, -0.5), Vector2::new(1.5, 1.5));
    raster.clip_boundary.clip_mode = ClipMode::Inside;
    let pixels = png([100, 20, 10]);
    let mut files = Files::default();
    files.images.insert(root(definition), &pixels);
    let result = compile_with(&doc, &CompileOptions::default(), &settings(&files)).unwrap();
    assert!(result.scene.pictures.is_empty());
    assert!(!result.diagnostics.iter().any(|d| d.kind == DiagnosticKind::ClipStandIn));
}

#[test]
fn xref_records_can_share_a_file_or_resolve_differently_and_cycles_include_the_root() {
    let mut shared = CadDocument::new();
    shared.layers.add(Layer::new("INK")).unwrap();
    line(&mut shared, "INK", 1.0);
    let back = block(&mut shared, "BACK", true, false);
    insert(&mut shared, "BACK", 0.0);
    let mut other = CadDocument::new();
    line(&mut other, "0", 2.0);
    let shared_bytes = DxfWriter::new(&shared).write_to_vec().unwrap();
    let mut host = CadDocument::new();
    host.header.retain_xref_visibility = true;
    let a = block(&mut host, "A", true, false);
    let b = block(&mut host, "B", true, false);
    let c = block(&mut host, "C", true, false);
    let unloaded = block(&mut host, "UNLOADED", true, true);
    let missing = block(&mut host, "MISSING", true, false);
    for (i, name) in ["A", "B", "C", "UNLOADED", "MISSING"].into_iter().enumerate() {
        insert(&mut host, name, i as f64 * 10.0);
    }
    for (name, color) in [("A|INK", 1), ("B|INK", 3)] {
        let mut layer = Layer::with_color(name, Color::Index(color));
        layer.flags.xref_dependent = true;
        host.layers.add(layer).unwrap();
    }
    let shared_id = DrawingId(11);
    let other_id = DrawingId(12);
    let mut files = Files::default();
    files.xrefs.extend([(root(a), shared_id), (root(b), shared_id), (root(c), other_id),
        (root(unloaded), DrawingId(99)), (id(shared_id, back), ROOT)]);
    files.drawings.extend([(shared_id, DrawingInput::Bytes(&shared_bytes)), (other_id, DrawingInput::Document(&other))]);
    let result = compile_with(&host, &CompileOptions::default(), &settings(&files)).unwrap();
    let mut seen: Vec<_> = result.scene.strokes.iter().map(|s| (s.points[0].x, s.points[0].y, s.style.rgb)).collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0], (0.0, 1.0, [255, 0, 0]));
    assert_eq!(seen[1], (10.0, 1.0, [0, 255, 0]));
    assert_eq!(seen[2].0, 20.0);
    assert_eq!(seen[2].1, 2.0);
    assert_eq!(files.loads.borrow().iter().filter(|&&id| id == shared_id).count(), 1);
    assert!(!files.loads.borrow().iter().any(|&id| id == ROOT || id == DrawingId(99)));
    assert_eq!(result.diagnostics.iter().filter(|d| d.kind == DiagnosticKind::XrefCycle).count(), 2);
    assert!(result.diagnostics.iter().any(|d| d.kind == DiagnosticKind::XrefUnloaded));
    let missing_resources: Vec<_> = result.diagnostics.iter()
        .filter_map(|d| match d.kind { DiagnosticKind::MissingResource { record, .. } => Some(record), _ => None })
        .collect();
    assert_eq!(missing_resources, [root(missing)]);
}

#[test]
fn bound_references_use_plot_layer_states_from_the_host_only_when_retained() {
    let mut part = CadDocument::new();
    part.layers.add(Layer::new("SOURCE-ON")).unwrap();
    let mut unplotted = Layer::new("SOURCE-OFF");
    unplotted.is_plottable = false;
    part.layers.add(unplotted).unwrap();
    part.layers.add(Layer::new("WINDOW-LAYER")).unwrap();
    let source_plotted = line(&mut part, "SOURCE-ON", 1.0);
    let source_unplotted = line(&mut part, "SOURCE-OFF", 2.0);
    let window_layer = line(&mut part, "WINDOW-LAYER", 3.0);

    let mut host = CadDocument::new();
    let attachment = block(&mut host, "PART", true, false);
    insert(&mut host, "PART", 0.0);
    let mut host_unplotted = Layer::new("PART|SOURCE-ON");
    host_unplotted.flags.xref_dependent = true;
    host_unplotted.flags.off = true;
    host_unplotted.handle = host.allocate_handle();
    host.layers.add(host_unplotted).unwrap();
    let mut host_plotted = Layer::new("PART|SOURCE-OFF");
    host_plotted.flags.xref_dependent = true;
    host_plotted.handle = host.allocate_handle();
    host.layers.add(host_plotted).unwrap();
    let mut host_window = Layer::new("PART|WINDOW-LAYER");
    host_window.flags.xref_dependent = true;
    let frozen = host.allocate_handle();
    host_window.handle = frozen;
    host.layers.add(host_window).unwrap();
    let first = window(&mut host, 30.0);
    let second = window(&mut host, 90.0);
    let Some(EntityType::Viewport(viewport)) = host.get_entity_mut(second) else {
        panic!("the second window");
    };
    viewport.frozen_layers.push(frozen);

    let drawing = DrawingId(11);
    let mut files = Files::default();
    files.xrefs.insert(root(attachment), drawing);
    files.drawings.insert(drawing, DrawingInput::Document(&part));
    let options = CompileOptions {
        space: DisplaySpace::Layout("Layout1".into()),
        skip_non_plot_layers: true,
        ..Default::default()
    };
    for (retain, expected) in [
        (true, &[(source_unplotted, first), (source_unplotted, second), (window_layer, first)][..]),
        (false, &[(source_plotted, first), (source_plotted, second), (window_layer, first), (window_layer, second)][..]),
    ] {
        host.header.retain_xref_visibility = retain;
        let result = compile_with(&host, &options, &settings(&files)).unwrap();
        let mut seen: Vec<_> = result.scene.strokes.iter().filter_map(|stroke| {
            let source = result.source(stroke.order)?;
            let record = source.record.filter(|record| record.drawing == drawing)?;
            let Showing::Viewport(viewport) = source.showing else { return None; };
            Some((record.handle, viewport.handle))
        }).collect();
        seen.sort_unstable();
        assert_eq!(seen, expected, "VISRETAIN={retain}");
    }
}

#[test]
fn a_nested_reference_uses_the_hosts_row_for_its_own_attachment_name() {
    let mut leaf = CadDocument::new();
    leaf.layers.add(Layer::new("WALL")).unwrap();
    leaf.layers.add(Layer::new("PAINT")).unwrap();
    line(&mut leaf, "WALL", 1.0);
    line(&mut leaf, "PAINT", 2.0);
    let mut parent = CadDocument::new();
    let nested = block(&mut parent, "A|B", true, false);
    parent.block_records.get_mut("A|B").unwrap().xref_path = "leaf.dwg".into();
    insert(&mut parent, "A|B", 0.0);
    let mut host = CadDocument::new();
    let parent_record = block(&mut host, "A", true, false);
    insert(&mut host, "A", 0.0);
    for (name, off) in [("B|WALL", true), ("A|B|WALL", false)] {
        let mut row = Layer::new(name);
        row.flags.xref_dependent = true;
        row.flags.off = off;
        host.layers.add(row).unwrap();
    }
    let mut dashed = LineType::new("ROOT-DASH");
    dashed.elements = vec![LineTypeElement::dash(0.3), LineTypeElement::space(0.2)];
    dashed.pattern_length = 0.5;
    host.line_types.add(dashed).unwrap();
    let mut paint = Layer::new("B|PAINT");
    paint.flags.xref_dependent = true;
    paint.line_type = "ROOT-DASH".into();
    host.layers.add(paint).unwrap();
    let files = Files {
        xrefs: HashMap::from([(root(parent_record), DrawingId(3)), (id(DrawingId(3), nested), DrawingId(4))]),
        drawings: HashMap::from([(DrawingId(3), DrawingInput::Document(&parent)), (DrawingId(4), DrawingInput::Document(&leaf))]),
        ..Default::default()
    };
    let options = CompileOptions {
        xref_files: vec![
            ("parts/base.dwg".into(), DxfWriter::new(&parent).write_to_vec().unwrap()),
            ("leaf.dwg".into(), DxfWriter::new(&leaf).write_to_vec().unwrap()),
        ],
        skip_non_plot_layers: true,
        ..Default::default()
    };
    for (retain, expected) in [(true, &[][..]), (false, &["B|WALL"][..])] {
        host.header.retain_xref_visibility = retain;
        let legacy = compile(&host, &options);
        let bound = compile_with(&host, &options, &settings(&files)).unwrap();
        for (entrypoint, scene) in [("compile", &legacy), ("compile_with", &bound.scene)] {
            let (wall, paint): (Vec<_>, Vec<_>) = scene.strokes.iter()
                .map(|stroke| stroke.style.layer.as_str())
                .partition(|layer| !layer.ends_with("|PAINT"));
            assert_eq!(wall, expected, "{entrypoint}, VISRETAIN={retain}");
            assert_eq!(paint, vec!["B|PAINT"; if retain { 3 } else { 1 }], "{entrypoint}, VISRETAIN={retain}");
        }
    }
}

#[test]
fn a_retained_linetype_uses_the_hosts_shape_and_text_styles() {
    let mut part = CadDocument::new();
    part.layers.add(Layer::new("INK")).unwrap();
    let mark = line(&mut part, "INK", 1.0);
    let mut host = CadDocument::new();
    let reference = block(&mut host, "PART", true, false);
    insert(&mut host, "PART", 0.0);
    host.header.retain_xref_visibility = true;
    let mut host_style = TextStyle::new("MARK");
    host_style.handle = host.allocate_handle();
    host_style.is_shape_file = true;
    host_style.font_file = "host.shp".into();
    let handle = host_style.handle;
    host.text_styles.add(host_style).unwrap();
    let complex = |content| LineTypeElement {
        length: -0.25,
        complex: Some(LineTypeComplexData { content, style_handle: handle, scale: 1.0, ..Default::default() }),
    };
    let mut pattern = LineType::new("HOST");
    pattern.elements = vec![
        complex(LineTypeComplexContent::Shape { shape_number: 132 }),
        complex(LineTypeComplexContent::Text { text: "A".into() }),
    ];
    pattern.pattern_length = 0.5;
    host.line_types.add(pattern).unwrap();
    let mut retained = Layer::new("PART|INK");
    retained.flags.xref_dependent = true;
    retained.line_type = "HOST".into();
    host.layers.add(retained).unwrap();
    let mut control_layer = Layer::new("CONTROL");
    control_layer.line_type = "HOST".into();
    host.layers.add(control_layer).unwrap();
    let control = line(&mut host, "CONTROL", 1.0);
    let files = Files {
        xrefs: HashMap::from([(root(reference), DrawingId(3))]),
        drawings: HashMap::from([(DrawingId(3), DrawingInput::Document(&part))]),
        ..Default::default()
    };
    let options = CompileOptions {
        font_files: vec![("host.shp".into(), b"*0,4,TEST\n6,2,0,0\n*132,6,MARK\n1,8,(0,6),2,0\n*65,6,A\n1,8,(0,6),2,0\n".to_vec())],
        xref_files: vec![("parts/base.dwg".into(), DxfWriter::new(&part).write_to_vec().unwrap())],
        ..Default::default()
    };
    let legacy = compile(&host, &options);
    let bound = compile_with(&host, &options, &settings(&files)).unwrap();
    for (entrypoint, scene) in [("compile", &legacy), ("compile_with", &bound.scene)] {
        let ink = |handle| scene.strokes.iter().filter(|stroke| stroke.source.handle == handle)
            .map(|stroke| stroke.points.as_slice()).collect::<Vec<_>>();
        let expected = ink(control);
        assert!(expected.iter().flat_map(|points| points.iter()).any(|point| point.y > 1.5));
        assert_eq!(ink(mark), expected, "{entrypoint}: attachment and host linetype ink");
    }
    let deferred = compile_with(&host, &options, &SheetOptions { text: acadrust::render::TextMode::Defer, ..settings(&files) }).unwrap();
    let owned: Vec<_> = deferred.text.iter()
        .filter(|item| deferred.source(item.order).unwrap().object == id(DrawingId(3), mark))
        .collect();
    assert!(!owned.is_empty());
    assert!(owned.iter().all(|item| item.font.primary == "host.shp"));
}

#[test]
fn a_reference_uses_the_hosts_attribute_and_frame_display_settings() {
    let mut part = CadDocument::new();
    part.header.attribute_visibility = 0;
    part.set_wipeout_frame(1);
    let mut mode = RasterVariables::new();
    mode.handle = part.allocate_handle();
    mode.display_image_frame = 1;
    part.objects.insert(mode.handle, ObjectType::RasterVariables(mode));
    block(&mut part, "LABEL", false, false);
    let mut label = Insert::new("LABEL", Vector3::ZERO);
    let mut tag = AttributeEntity::simple("VISIBLE", "H");
    let tagged = part.allocate_handle();
    tag.common.handle = tagged;
    label.attributes.push(tag);
    part.add_entity(EntityType::Insert(Box::new(label))).unwrap();
    let mask = part.add_entity(EntityType::Wipeout(Box::new(Wipeout::from_corners(
        Vector3::ZERO, Vector3::UNIT_X + Vector3::UNIT_Y,
    )))).unwrap();
    let raster = image(&mut part, "unbound.png", Handle::NULL, 8.0);

    let mut host = CadDocument::new();
    host.header.attribute_visibility = 1;
    host.set_wipeout_frame(0);
    let mut mode = RasterVariables::new();
    mode.handle = host.allocate_handle();
    mode.display_image_frame = 0;
    host.objects.insert(mode.handle, ObjectType::RasterVariables(mode));
    let attach = block(&mut host, "PART", true, false);
    insert(&mut host, "PART", 0.0);
    let files = Files {
        xrefs: HashMap::from([(root(attach), DrawingId(3))]),
        drawings: HashMap::from([(DrawingId(3), DrawingInput::Document(&part))]),
        ..Default::default()
    };
    let options = CompileOptions {
        skip_non_plot_layers: true,
        xref_files: vec![("parts/base.dwg".into(), DxfWriter::new(&part).write_to_vec().unwrap())],
        ..Default::default()
    };
    let legacy = compile(&host, &options);
    let bound = compile_with(&host, &options, &settings(&files)).unwrap();
    for scene in [&legacy, &bound.scene] {
        assert!(scene.strokes.iter().any(|stroke| stroke.source.handle == tagged));
        assert!(scene.fills.iter().any(|fill| fill.source.handle == mask && fill.background));
        assert!(!scene.strokes.iter().any(|stroke| [mask, raster].contains(&stroke.source.handle)));
    }
}

#[test]
fn reference_depth_and_distinct_drawing_limits_do_not_return_partial_sheets() {
    let mut leaf = CadDocument::new();
    line(&mut leaf, "0", 0.0);
    let mut branch = CadDocument::new();
    let nested = block(&mut branch, "NESTED", true, false);
    insert(&mut branch, "NESTED", 0.0);
    let mut doc = CadDocument::new();
    let first = block(&mut doc, "FIRST", true, false);
    insert(&mut doc, "FIRST", 0.0);
    let branch_id = DrawingId(1);
    let leaf_id = DrawingId(2);
    let mut files = Files::default();
    files.xrefs.extend([(root(first), branch_id), (id(branch_id, nested), leaf_id)]);
    files.drawings.extend([(branch_id, DrawingInput::Document(&branch)), (leaf_id, DrawingInput::Document(&leaf))]);
    let display = CompileOptions::default();
    for (limits, depth) in [
        (XrefLimits { max_drawings: 2, max_depth: 1 }, true),
        (XrefLimits { max_drawings: 1, max_depth: 2 }, false),
    ] {
        let result = compile_with(&doc, &display, &SheetOptions { xref_limits: limits, ..settings(&files) });
        match result {
            Err(CompileLimit::XrefDepth { record, limit: 1 }) if depth => assert_eq!(record, id(branch_id, nested)),
            Err(CompileLimit::XrefDrawings { record, limit: 1 }) if !depth => assert_eq!(record, id(branch_id, nested)),
            _ => panic!("expected the reached reference to hit the configured limit"),
        }
    }
}

#[test]
fn the_default_drawing_limit_accepts_256_and_refuses_the_next() {
    let mut leaf = CadDocument::new();
    line(&mut leaf, "0", 0.0);
    let mut doc = CadDocument::new();
    let mut files = Files::default();
    let display = CompileOptions::default();
    for i in 1..=257 {
        let name = format!("PART-{i}");
        let record = block(&mut doc, &name, true, false);
        insert(&mut doc, &name, f64::from(i) * 2.0);
        let drawing = DrawingId(1000 + i);
        files.xrefs.insert(root(record), drawing);
        files.drawings.insert(drawing, DrawingInput::Document(&leaf));
        if i == 256 {
            let result = compile_with(&doc, &display, &settings(&files)).unwrap();
            assert_eq!(result.scene.strokes.len(), 256);
        }
        if i == 257 {
            let result = compile_with(&doc, &display, &settings(&files));
            assert!(matches!(result, Err(CompileLimit::XrefDrawings { record: rejected, limit: 256 })
                if rejected == root(record)));
        }
    }
}

fn window(doc: &mut CadDocument, x: f64) -> Handle {
    let mut window = Viewport::new();
    window.id = 2;
    window.center = Vector3::new(x, 0.0, 0.0);
    window.width = 40.0;
    window.height = 40.0;
    window.view_height = 20.0;
    window.view_direction = Vector3::UNIT_Z;
    doc.add_entity_to_layout(EntityType::Viewport(Box::new(window)), "Layout1").unwrap()
}

#[test]
fn a_referred_block_array_names_each_cell_and_window_and_stored_attribute() {
    let mut part = CadDocument::new();
    let inner = block(&mut part, "INNER", false, false);
    let mut member = Line::from_coords(0.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    member.common.owner_handle = inner;
    let member = part.add_entity(EntityType::Line(member)).unwrap();
    let mut array = Insert::new("INNER", Vector3::ZERO);
    array.row_count = 2;
    array.column_count = 2;
    array.row_spacing = 3.0;
    array.column_spacing = 4.0;
    let mut attr = AttributeEntity::simple("TAG", "A");
    let attribute = part.allocate_handle();
    attr.common.handle = attribute;
    attr.height = 1.0;
    array.attributes.push(attr);
    let array = part.add_entity(EntityType::Insert(Box::new(array))).unwrap();
    let mut doc = CadDocument::new();
    let external_record = block(&mut doc, "PART", true, false);
    let external = insert(&mut doc, "PART", 0.0);
    let first = window(&mut doc, 30.0);
    let second = window(&mut doc, 90.0);
    let paper = doc.add_entity_to_layout(EntityType::Line(Line::from_coords(0.0, 30.0, 0.0, 1.0, 30.0, 0.0)), "Layout1").unwrap();
    let part_id = DrawingId(2);
    let mut files = Files::default();
    files.xrefs.insert(root(external_record), part_id);
    files.drawings.insert(part_id, DrawingInput::Document(&part));
    let options = CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() };
    let result = compile_with(&doc, &options, &settings(&files)).unwrap();
    assert_eq!(result.viewports.iter().map(|v| v.record).collect::<Vec<_>>(), [root(first), root(second)]);
    for (view, x) in result.viewports.iter().zip([30.0, 90.0]) {
        let ViewportProjection::Plan { origin, axis_x, .. } = view.projection else { panic!("top view"); };
        assert_eq!(origin.x, x);
        assert_eq!(axis_x.x, 2.0);
        assert_eq!(view.boundary.polygon.len(), 4);
    }
    let mut seen = Vec::new();
    let mut attribute_shown = false;
    for stroke in &result.scene.strokes {
        let source = result.source(stroke.order).unwrap();
        if source.record == Some(id(part_id, attribute)) {
            assert_eq!(source.object, id(part_id, array));
            attribute_shown = true;
        }
        if source.object == root(paper) {
            assert_eq!(source.showing, Showing::Paper);
        }
        if source.object != id(part_id, member) { continue; }
        assert_eq!(source.record, Some(id(part_id, member)));
        let [xref, cell] = &*source.instances else { panic!("xref followed by the array"); };
        assert_eq!(xref.insert, root(external));
        assert_eq!(xref.block, root(external_record));
        assert_eq!(xref.kind, InstanceKind::Xref { drawing: part_id });
        assert_eq!(cell.kind, InstanceKind::Block);
        assert_eq!(cell.insert, id(part_id, array));
        assert_eq!(cell.block, id(part_id, inner));
        let (viewport, center) = match source.showing {
            Showing::Viewport(v) if v == root(first) => (0, 30.0),
            Showing::Viewport(v) if v == root(second) => (1, 90.0),
            _ => panic!("a model member seen through a window"),
        };
        let ArrayCell { row, column } = cell.cell;
        assert_eq!(stroke.points[0], Vector3::new(center + 8.0 * f64::from(column), 6.0 * f64::from(row), 0.0));
        seen.push((viewport, row, column));
    }
    seen.sort_unstable();
    assert_eq!(seen, [(0, 0, 0), (0, 0, 1), (0, 1, 0), (0, 1, 1), (1, 0, 0), (1, 0, 1), (1, 1, 0), (1, 1, 1)]);
    assert!(attribute_shown);
}
