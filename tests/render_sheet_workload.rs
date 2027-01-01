//! A generated workload for measuring reference loading, clipping and hatching.
#![cfg(feature = "render")]

use std::collections::HashMap;
use std::time::Instant;

use acadrust::entities::{BoundaryEdge, BoundaryPath, EntityType, Hatch, HatchPattern, HatchPatternLine, Insert, Line, LwPolyline, PolylineEdge, Viewport};
use acadrust::objects::{Dictionary, ObjectType, SpatialFilter};
use acadrust::render::{compile_with, CompileOptions, DisplaySpace, DrawingId, DrawingInput, RecordId, SheetOptions, SheetResources};
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::{BlockRecord, CadDocument, DwgWriter};

#[derive(Default)]
struct Inputs {
    links: HashMap<Handle, DrawingId>,
    drawings: Vec<Vec<u8>>,
}

impl SheetResources for Inputs {
    fn xref(&self, record: RecordId) -> Option<DrawingId> {
        (record.drawing == DrawingId(0)).then(|| self.links.get(&record.handle).copied()).flatten()
    }
    fn drawing(&self, id: DrawingId) -> Option<DrawingInput<'_>> {
        self.drawings.get(id.0 as usize - 1).map(|bytes| DrawingInput::Bytes(bytes))
    }
    fn image(&self, _: RecordId) -> Option<&[u8]> { None }
}

fn polygon(radius: f64, corners: usize) -> Vec<Vector2> {
    (0..corners).map(|i| {
        let a = std::f64::consts::TAU * (i as f64 / corners as f64);
        let r = if i % 2 == 0 { radius } else { radius * 0.85 };
        let (sin, cos) = a.sin_cos();
        Vector2::new(r * cos, r * sin)
    }).collect()
}

fn detail(off: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    for i in 0..1200 {
        let x = f64::from(i % 60) * 4.0 - 120.0;
        let y = f64::from(i / 60) * 12.0 - 120.0;
        doc.add_entity(EntityType::Line(Line::from_coords(x, y, 0.0, x + 3.0, y + 4.0, 0.0))).unwrap();
    }
    let mut pattern = HatchPattern::new("CROSS");
    for angle in [0.3, 1.5] {
        pattern.lines.push(HatchPatternLine { angle, base_point: Vector2::new(off, 0.0), offset: Vector2::new(0.3, 0.25), dash_lengths: Vec::new() });
    }
    let mut path = BoundaryPath::new();
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(polygon(115.0, 16), true)));
    let mut hatch = Hatch::with_pattern(pattern);
    hatch.paths.push(path);
    doc.add_entity(EntityType::Hatch(Box::new(hatch))).unwrap();
    doc
}

fn filtered_insert(doc: &mut CadDocument, name: &str, at: Vector3) {
    let insert = doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, at)))).unwrap();
    let extension = doc.ensure_extension_dictionary(insert);
    let mut dictionary = Dictionary::new();
    dictionary.handle = doc.allocate_handle();
    dictionary.owner = extension;
    let mut filter = SpatialFilter::new();
    filter.handle = doc.allocate_handle();
    filter.owner = dictionary.handle;
    filter.boundary_points = polygon(90.0, 48);
    dictionary.add_entry("SPATIAL", filter.handle);
    let Some(ObjectType::Dictionary(extension)) = doc.objects.get_mut(&extension) else { panic!("insert dictionary"); };
    extension.add_entry("ACAD_FILTER", dictionary.handle);
    doc.objects.insert(filter.handle, ObjectType::SpatialFilter(Box::new(filter)));
    doc.objects.insert(dictionary.handle, ObjectType::Dictionary(dictionary));
}

#[test]
#[ignore = "run explicitly to measure the generated workload"]
fn repeated_references_with_many_sided_clips_and_detail_windows() {
    let mut host = CadDocument::new();
    let mut inputs = Inputs::default();
    for i in 0..20 {
        let name = format!("DETAIL_{i}");
        let mut block = BlockRecord::new(&name);
        block.handle = host.allocate_handle();
        block.flags.is_xref = true;
        block.xref_path = "detail.dwg".into();
        inputs.links.insert(block.handle, DrawingId(i + 1));
        inputs.drawings.push(DwgWriter::write_to_vec(&detail(f64::from(i) * 0.1)).unwrap());
        host.block_records.add(block).unwrap();
        for repeat in 0..3 {
            filtered_insert(&mut host, &name, Vector3::new(f64::from(i % 5) * 220.0, f64::from(i / 5 + repeat * 4) * 220.0, 0.0));
        }
    }
    for i in 0..10 {
        let center = Vector3::new(f64::from(i % 5) * 100.0, f64::from(i / 5) * 100.0, 0.0);
        let mut circle = LwPolyline::from_points(polygon(45.0, 48).into_iter().map(|p| p + Vector2::new(center.x, center.y)).collect());
        circle.is_closed = true;
        let clip = host.add_entity_to_layout(EntityType::LwPolyline(circle), "Layout1").unwrap();
        let mut viewport = Viewport::new();
        viewport.id = 2;
        viewport.width = 90.0;
        viewport.height = 90.0;
        viewport.view_height = 150.0;
        viewport.center = center;
        viewport.view_center = Vector3::new(f64::from(i % 5) * 220.0, f64::from(i / 5) * 220.0, 0.0);
        viewport.clip_boundary_handle = clip;
        host.add_entity_to_layout(EntityType::Viewport(Box::new(viewport)), "Layout1").unwrap();
    }
    let display = CompileOptions { space: DisplaySpace::Layout("Layout1".into()), ..Default::default() };
    let start = Instant::now();
    let sheet = compile_with(&host, &display, &SheetOptions { resources: Some(&inputs), ..Default::default() }).unwrap();
    eprintln!("sheet compile: {:?}, {} strokes", start.elapsed(), sheet.scene.strokes.len());
    assert_eq!(sheet.viewports.len(), 10);
    assert!(sheet.scene.strokes.iter().any(|s| sheet.source(s.order).is_some_and(|source| !source.instances.is_empty())));
}
