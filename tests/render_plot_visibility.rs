#![cfg(feature = "render")]

use acadrust::entities::{AttributeDefinition, AttributeEntity, Dimension, DimensionLinear, EntityType, Insert, Line, Solid, Viewport, Wipeout};
use acadrust::objects::{Layout, ObjectType, SortEntitiesTable};
use acadrust::render::{compile, compile_with, CompileOptions, DisplaySpace, LinetypeMode, Scene, SheetOptions};
use acadrust::tables::{BlockRecord, Layer, LineType, LineTypeElement};
use acadrust::types::{Color, Handle, LineWeight, Vector3};
use acadrust::{CadDocument, DwgWriter};

fn plot(doc: &CadDocument) -> Scene {
    compile(doc, &CompileOptions {
        space: DisplaySpace::Layout("Layout1".into()),
        skip_non_plot_layers: true,
        ..CompileOptions::default()
    })
}

#[expect(clippy::iter_over_hash_type, reason = "sets independent layout flags; the order cannot affect the fixture")]
fn for_layouts(doc: &mut CadDocument, mut set: impl FnMut(&mut Layout)) {
    for object in doc.objects.values_mut() {
        if let ObjectType::Layout(layout) = object {
            set(layout);
        }
    }
}

fn line(y: f64) -> Line {
    Line::from_coords(-4.0, y, 0.0, 4.0, y, 0.0)
}

fn paper(doc: &mut CadDocument, entity: EntityType) -> Handle {
    doc.add_entity_to_layout(entity, "Layout1").unwrap()
}

fn block(doc: &mut CadDocument, name: &str) -> Handle {
    let mut record = BlockRecord::new(name);
    record.handle = doc.allocate_handle();
    let handle = record.handle;
    doc.block_records.add(record).unwrap();
    handle
}

fn holder_layer(doc: &mut CadDocument) {
    doc.layers.add(Layer::new("Holder")).unwrap();
}

#[derive(Clone, Copy, Debug)]
enum LayerMode { On, Off, Frozen, NoPlot }

fn set_layer(doc: &mut CadDocument, mode: LayerMode) {
    let layer = doc.layers.get_mut("Holder").unwrap();
    layer.flags.off = matches!(mode, LayerMode::Off);
    layer.flags.frozen = matches!(mode, LayerMode::Frozen);
    layer.is_plottable = !matches!(mode, LayerMode::NoPlot);
}

#[test]
fn a_viewports_own_layer_controls_only_its_border() {
    let mut doc = CadDocument::new();
    holder_layer(&mut doc);
    let model = doc.add_entity(EntityType::Line(line(0.0))).unwrap();
    let mut viewport = Viewport::new();
    viewport.common.layer = "Holder".into();
    viewport.id = 2;
    viewport.width = 20.0;
    viewport.height = 20.0;
    viewport.view_height = 20.0;
    viewport.view_direction = Vector3::UNIT_Z;
    let border = paper(&mut doc, EntityType::Viewport(Box::new(viewport)));
    let sees = |doc: &CadDocument| {
        let scene = plot(doc);
        let drawn = |handle| scene.strokes.iter().any(|s| s.source.handle == handle);
        (drawn(border), drawn(model))
    };
    for (mode, frame) in [
        (LayerMode::On, true), (LayerMode::Off, false),
        (LayerMode::Frozen, false), (LayerMode::NoPlot, false),
    ] {
        set_layer(&mut doc, mode);
        assert_eq!(sees(&doc), (frame, true), "viewport on {mode:?} layer");
    }
    set_layer(&mut doc, LayerMode::On);
    let Some(EntityType::Viewport(window)) = doc.get_entity_mut(border) else {
        panic!("missing viewport");
    };
    window.common.invisible = true;
    assert_eq!(sees(&doc), (false, true), "invisible viewport");

    let Some(EntityType::Viewport(window)) = doc.get_entity_mut(border) else {
        panic!("missing viewport");
    };
    window.common.invisible = false;
    window.status.is_off = true;
    assert_eq!(sees(&doc), (true, false), "switched-off viewport");
}

#[test]
fn an_off_insert_layer_hides_only_children_on_its_effective_layer() {
    let mut doc = CadDocument::new();
    holder_layer(&mut doc);
    doc.layers.add(Layer::new("Marks")).unwrap();
    let owner = block(&mut doc, "MARK");
    let mut inherited = line(1.0);
    inherited.common.owner_handle = owner;
    let inherited = doc.add_entity(EntityType::Line(inherited)).unwrap();
    let mut separate = line(2.0);
    separate.common.owner_handle = owner;
    separate.common.layer = "Marks".into();
    let separate = doc.add_entity(EntityType::Line(separate)).unwrap();
    let nested_owner = block(&mut doc, "NESTED");
    let mut grandchild = line(3.0);
    grandchild.common.owner_handle = nested_owner;
    grandchild.common.layer = "Marks".into();
    let grandchild = doc.add_entity(EntityType::Line(grandchild)).unwrap();
    let mut nested = Insert::new("NESTED", Vector3::ZERO);
    nested.common.owner_handle = owner;
    doc.add_entity(EntityType::Insert(Box::new(nested))).unwrap();

    let mut insert = Insert::new("MARK", Vector3::ZERO);
    insert.common.layer = "Holder".into();
    let mut attribute = AttributeEntity::new("LABEL".into(), "H".into());
    attribute.common.layer = "Marks".into();
    attribute.common.handle = doc.allocate_handle();
    attribute.insertion_point.y = 4.0;
    let attribute_handle = attribute.common.handle;
    insert.attributes.push(attribute);
    paper(&mut doc, EntityType::Insert(Box::new(insert)));

    let handles = [inherited, separate, grandchild, attribute_handle];
    for (mode, expected) in [
        (LayerMode::On, [true; 4]),
        (LayerMode::Off, [false, true, true, true]),
        (LayerMode::Frozen, [false; 4]),
        (LayerMode::NoPlot, [false; 4]),
    ] {
        set_layer(&mut doc, mode);
        let scene = plot(&doc);
        let observed = handles.map(|handle| scene.strokes.iter().any(|s| s.source.handle == handle));
        assert_eq!(observed, expected, "layer-0 child, named child, grandchild and attribute of block on {mode:?} layer");
    }
}

#[test]
fn defpoints_suppresses_other_layers_only_when_its_plot_flag_is_off() {
    let mut doc = CadDocument::new();
    doc.layers.add(Layer::new("Defpoints")).unwrap();
    doc.layers.add(Layer::new("Marks")).unwrap();
    let owner = block(&mut doc, "MARK");
    let mut inherited = line(1.0);
    inherited.common.owner_handle = owner;
    let inherited = doc.add_entity(EntityType::Line(inherited)).unwrap();
    let mut separate = line(2.0);
    separate.common.owner_handle = owner;
    separate.common.layer = "Marks".into();
    let separate = doc.add_entity(EntityType::Line(separate)).unwrap();
    let mut direct = line(3.0);
    direct.common.layer = "Defpoints".into();
    let direct = paper(&mut doc, EntityType::Line(direct));
    let mut insert = Insert::new("MARK", Vector3::ZERO);
    insert.common.layer = "Defpoints".into();
    paper(&mut doc, EntityType::Insert(Box::new(insert)));

    for plottable in [true, false] {
        doc.layers.get_mut("Defpoints").unwrap().is_plottable = plottable;
        let scene = plot(&doc);
        let observed = [direct, inherited, separate]
            .map(|handle| scene.strokes.iter().any(|stroke| stroke.source.handle == handle));
        assert_eq!(observed, [false, false, plottable], "Defpoints plot flag={plottable}");
    }
}

#[test]
fn an_off_dimension_layer_keeps_cached_marks_on_other_layers() {
    let mut doc = CadDocument::new();
    holder_layer(&mut doc);
    doc.layers.add(Layer::new("Marks")).unwrap();
    let owner = block(&mut doc, "*D1");
    let mut separate = line(2.0);
    separate.common.owner_handle = owner;
    separate.common.layer = "Marks".into();
    let child = doc.add_entity(EntityType::Line(separate)).unwrap();
    let mut dimension = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0));
    dimension.base.block_name = "*D1".into();
    dimension.base.common.layer = "Holder".into();
    let host = paper(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dimension))));
    let drawn = |doc: &CadDocument| plot(doc).strokes.iter().any(|s| s.source.handle == child && s.source.insert_path.contains(&host));
    for (mode, expected) in [
        (LayerMode::On, true), (LayerMode::Off, true),
        (LayerMode::Frozen, false), (LayerMode::NoPlot, false),
    ] {
        set_layer(&mut doc, mode);
        assert_eq!(drawn(&doc), expected, "cached mark in dimension on {mode:?} layer");
    }
}

#[test]
fn an_off_xref_layer_keeps_marks_on_other_layers() {
    let mut external = CadDocument::new();
    external.layers.add(Layer::new("Marks")).unwrap();
    let mut mark = line(2.0);
    mark.common.layer = "Marks".into();
    let child = external.add_entity(EntityType::Line(mark)).unwrap();

    let mut doc = CadDocument::new();
    holder_layer(&mut doc);
    let mut reference = BlockRecord::new("REFERENCE");
    reference.xref_path = "marks.dwg".into();
    reference.flags.is_xref = true;
    doc.block_records.add(reference).unwrap();
    let mut insert = Insert::new("REFERENCE", Vector3::ZERO);
    insert.common.layer = "Holder".into();
    let host = paper(&mut doc, EntityType::Insert(Box::new(insert)));
    let options = CompileOptions {
        space: DisplaySpace::Layout("Layout1".into()),
        skip_non_plot_layers: true,
        xref_files: vec![("marks.dwg".into(), DwgWriter::write_to_vec(&external).unwrap())],
        ..CompileOptions::default()
    };
    let drawn = |doc: &CadDocument| compile(doc, &options).strokes.iter().any(|s| s.source.handle == child && s.source.insert_path.contains(&host));
    for (mode, expected) in [
        (LayerMode::On, true), (LayerMode::Off, true),
        (LayerMode::Frozen, false), (LayerMode::NoPlot, false),
    ] {
        set_layer(&mut doc, mode);
        assert_eq!(drawn(&doc), expected, "xref mark through insertion on {mode:?} layer");
    }
}

#[test]
fn dimensions_on_the_reserved_constraint_layer_do_not_plot() {
    let mut doc = CadDocument::new();
    doc.layers.add(Layer::new("*ADSK_CONSTRAINTS")).unwrap();
    let mut dimension = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(20.0, 0.0, 0.0));
    dimension.definition_point.y = 5.0;
    let regular = paper(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dimension.clone()))));
    dimension.base.common.layer = "*ADSK_CONSTRAINTS".into();
    let constraint = paper(&mut doc, EntityType::Dimension(Box::new(Dimension::Linear(dimension))));
    let scene = plot(&doc);
    assert!(scene.strokes.iter().any(|s| s.source.handle == regular));
    assert!(!scene.strokes.iter().any(|s| s.source.handle == constraint)
        && !scene.fills.iter().any(|s| s.source.handle == constraint)
        && !scene.glyphs.iter().any(|s| s.source.handle == constraint), "constraint dimension left ink on the plot");
}

#[test]
fn wipeout_frame_mode_controls_only_the_plot_outline() {
    let mut doc = CadDocument::new();
    let wipeout = Wipeout::from_corners(Vector3::ZERO, Vector3::new(10.0, 5.0, 0.0));
    let handle = paper(&mut doc, EntityType::Wipeout(Box::new(wipeout)));
    for (mode, border) in [(0, false), (2, false), (1, true)] {
        doc.set_wipeout_frame(mode);
        let scene = plot(&doc);
        assert!(scene.fills.iter().any(|f| f.source.handle == handle), "mask missing at WIPEOUTFRAME={mode}");
        assert_eq!(scene.strokes.iter().any(|s| s.source.handle == handle), border, "outline at WIPEOUTFRAME={mode}");
    }
}

#[test]
fn plotted_lineweight_does_not_follow_lwdisplay() {
    let mut doc = CadDocument::new();
    doc.header.lineweight_display = false;
    let mut mark = line(0.0);
    mark.common.line_weight = LineWeight::Value(70);
    let handle = paper(&mut doc, EntityType::Line(mark));
    for (screen, plotted, plot_styles, scale, expected) in [
        (false, true, false, false, 0.7),
        (true, false, false, false, 0.0),
        (false, false, true, false, 0.0),
        (false, true, false, true, 0.35),
    ] {
        doc.header.lineweight_display = screen;
        for_layouts(&mut doc, |layout| {
            layout.plot_flags.print_lineweights = plotted;
            layout.plot_flags.plot_plot_styles = plot_styles;
            layout.plot_flags.scale_lineweights = scale;
            layout.plot_flags.use_standard_scale = false;
            layout.plot_scale_numerator = 1.0;
            layout.plot_scale_denominator = 2.0;
        });
        let scene = plot(&doc);
        let style = &scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap().style;
        assert!((style.lineweight_mm - expected).abs() < 1e-9, "LWDISPLAY={screen}, plot lineweights={plotted}, plot styles={plot_styles}, scale weights={scale}: {} mm", style.lineweight_mm);
    }
}

#[test]
fn fit_and_pixel_plots_keep_physical_lineweight() {
    let mut doc = CadDocument::new();
    let mut mark = line(0.0);
    mark.common.line_weight = LineWeight::Value(70);
    let model = doc.add_entity(EntityType::Line(mark.clone())).unwrap();
    let paper = paper(&mut doc, EntityType::Line(mark));
    for (space, handle, standard, units, expected) in [
        (DisplaySpace::Model, model, false, 1, 0.35),
        (DisplaySpace::Layout("Layout1".into()), paper, true, 1, 0.7),
        (DisplaySpace::Layout("Layout1".into()), paper, false, 2, 0.7),
        (DisplaySpace::Layout("Layout1".into()), paper, false, 1, 0.35),
    ] {
        for_layouts(&mut doc, |layout| {
            layout.plot_flags.print_lineweights = true;
            layout.plot_flags.scale_lineweights = true;
            layout.plot_flags.use_standard_scale = standard;
            layout.plot_scale_type = 0;
            layout.plot_scale_factor = 0.5;
            layout.plot_scale_numerator = 1.0;
            layout.plot_scale_denominator = 2.0;
            layout.plot_paper_units = units;
        });
        let options = CompileOptions { space, skip_non_plot_layers: true, ..CompileOptions::default() };
        let result = compile_with(&doc, &options, &SheetOptions::default()).unwrap();
        let mark = result.scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
        assert!((mark.style.lineweight_mm - expected).abs() < 1e-9, "standard={standard}, units={units}, weight={}", mark.style.lineweight_mm);
    }
}

#[test]
fn model_plot_uses_its_saved_weight_and_scale_flags() {
    let mut doc = CadDocument::new();
    let mut mark = line(0.0);
    mark.common.line_weight = LineWeight::Value(70);
    let handle = doc.add_entity(EntityType::Line(mark)).unwrap();
    for (plotted, scaled, expected) in [(true, false, 0.7), (true, true, 0.014), (false, true, 0.0)] {
        for_layouts(&mut doc, |layout| {
            layout.plot_flags.print_lineweights = plotted;
            layout.plot_flags.plot_plot_styles = false;
            layout.plot_flags.scale_lineweights = scaled;
            layout.plot_flags.use_standard_scale = false;
            layout.plot_scale_numerator = 1.0;
            layout.plot_scale_denominator = 50.0;
        });
        let options = CompileOptions { skip_non_plot_layers: true, ..Default::default() };
        let result = compile_with(&doc, &options, &SheetOptions::default()).unwrap();
        let stroke = result.scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
        assert!((stroke.style.lineweight_mm - expected).abs() < 1e-9);
    }
}

fn root_byblock_marks(configure: impl Fn(&mut acadrust::entities::EntityCommon)) -> (Scene, [Handle; 2]) {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("Dashed");
    pattern.elements = vec![LineTypeElement::dash(2.0), LineTypeElement::space(1.0)];
    pattern.pattern_length = 3.0;
    doc.line_types.add(pattern).unwrap();
    let mut layer = Layer::with_color("Marks", Color::RED);
    layer.line_weight = LineWeight::Value(70);
    layer.line_type = "Dashed".into();
    doc.layers.add(layer).unwrap();
    for_layouts(&mut doc, |layout| layout.plot_flags.print_lineweights = true);
    let owner = block(&mut doc, "MARK");
    let mut member = Line::from_coords(-8.0, 0.0, 0.0, 8.0, 0.0, 0.0);
    member.common.layer = "Marks".into();
    configure(&mut member.common);
    let root = paper(&mut doc, EntityType::Line(member.clone()));
    member.common.owner_handle = owner;
    let child = doc.add_entity(EntityType::Line(member)).unwrap();
    let mut insert = Insert::new("MARK", Vector3::UNIT_Y * 4.0);
    insert.common.layer = "Marks".into();
    configure(&mut insert.common);
    paper(&mut doc, EntityType::Insert(Box::new(insert)));
    (plot(&doc), [root, child])
}

#[test]
fn ink_keeps_the_number_of_its_colour_and_a_true_colour_has_none() {
    let screen = Color::Index(9).rgb().unwrap();
    for (color, layer, number) in [
        (Color::Index(9), Color::RED, Some(9)),
        (Color::ByLayer, Color::Index(9), Some(9)),
        (Color::Rgb { r: screen.0, g: screen.1, b: screen.2 }, Color::RED, None),
    ] {
        let mut doc = CadDocument::new();
        doc.layers.add(Layer::with_color("Marks", layer)).unwrap();
        let owner = block(&mut doc, "MARK");
        let mut member = Line::from_coords(-8.0, 0.0, 0.0, 8.0, 0.0, 0.0);
        member.common.owner_handle = owner;
        member.common.color = Color::ByBlock;
        doc.add_entity(EntityType::Line(member)).unwrap();
        let mut insert = Insert::new("MARK", Vector3::ZERO);
        insert.common.layer = "Marks".into();
        insert.common.color = color;
        paper(&mut doc, EntityType::Insert(Box::new(insert)));
        let scene = plot(&doc);
        assert!(!scene.strokes.is_empty());
        for stroke in &scene.strokes {
            assert_eq!((stroke.style.aci, stroke.style.rgb), (number, screen.into()));
        }
    }
}

#[test]
fn root_byblock_colour_is_aci_seven_and_is_inherited() {
    let (scene, handles) = root_byblock_marks(|common| common.color = Color::ByBlock);
    for handle in handles {
        let ink = scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
        assert_eq!((ink.style.aci7, ink.style.aci), (true, Some(7)), "{handle:?} took its layer colour rather than ACI 7");
    }
}

#[test]
fn root_byblock_lineweight_is_default_and_is_inherited() {
    let (scene, handles) = root_byblock_marks(|common| common.line_weight = LineWeight::ByBlock);
    for handle in handles {
        let ink = scene.strokes.iter().find(|stroke| stroke.source.handle == handle).unwrap();
        assert!((ink.style.lineweight_mm - 0.25).abs() < 1e-9, "{handle:?} took its layer weight");
    }
}

#[test]
fn root_byblock_linetype_is_solid_and_is_inherited() {
    let (scene, handles) = root_byblock_marks(|common| common.linetype = "ByBlock".into());
    for handle in handles {
        let mut ink = scene.strokes.iter().filter(|stroke| stroke.source.handle == handle);
        let stroke = ink.next().unwrap();
        assert!(ink.next().is_none() && stroke.pattern.is_none());
        assert!((stroke.points[0].x + 8.0).abs() < 1e-9 && (stroke.points[1].x - 8.0).abs() < 1e-9);
    }
}

#[test]
fn a_block_twice_as_large_plots_longer_lines_and_not_longer_dashes() {
    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("Dashed");
    pattern.elements = vec![LineTypeElement::dash(5.0), LineTypeElement::space(2.0)];
    pattern.pattern_length = 7.0;
    doc.line_types.add(pattern).unwrap();
    let owner = block(&mut doc, "MARK");
    let mut member = Line::from_coords(0.0, 0.0, 0.0, 15.0, 0.0, 0.0);
    member.common.linetype = "Dashed".into();
    member.common.owner_handle = owner;
    doc.add_entity(EntityType::Line(member)).unwrap();
    paper(&mut doc, EntityType::Insert(Box::new(Insert::new("MARK", Vector3::ZERO).with_scale(2.0, 2.0, 1.0))));
    let scene = compile(&doc, &CompileOptions {
        space: DisplaySpace::Layout("Layout1".into()),
        skip_non_plot_layers: true,
        linetype_mode: LinetypeMode::Cut,
        ..CompileOptions::default()
    });
    let mut dashes: Vec<_> = scene.strokes.iter()
        .map(|stroke| (stroke.points[0].x, stroke.points[stroke.points.len() - 1].x)).collect();
    dashes.sort_by(|a, b| a.0.total_cmp(&b.0));
    let expected = [(0.0, 3.5), (5.5, 10.5), (12.5, 17.5), (19.5, 24.5), (26.5, 30.0)];
    assert_eq!(dashes.len(), expected.len(), "{dashes:?}");
    assert!(dashes.iter().zip(expected).all(|(a, b)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9), "{dashes:?}");
}

/// The lines of a hatch have the dashes of its pattern and none of a
/// linetype.
#[test]
fn hatch_lines_plot_unbroken_on_a_dashed_layer() {
    use acadrust::entities::{BoundaryEdge, BoundaryPath, Hatch, HatchPattern, HatchPatternLine, PolylineEdge};
    use acadrust::types::Vector2;

    let mut doc = CadDocument::new();
    let mut pattern = LineType::new("Dashed");
    pattern.elements = vec![LineTypeElement::dash(2.0), LineTypeElement::space(1.0)];
    pattern.pattern_length = 3.0;
    doc.line_types.add(pattern).unwrap();
    let mut layer = Layer::new("Marks");
    layer.line_type = "Dashed".into();
    doc.layers.add(layer).unwrap();
    let mut lines = HatchPattern::new("LINES");
    lines.add_line(HatchPatternLine {
        angle: 0.0, base_point: Vector2::new(0.0, 0.5), offset: Vector2::new(0.0, 1.0), dash_lengths: Vec::new(),
    });
    let mut hatch = Hatch::with_pattern(lines);
    let corners = [(0.0, 0.0), (20.0, 0.0), (20.0, 4.0), (0.0, 4.0)];
    let mut path = BoundaryPath::new();
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(corners.iter().map(|&(x, y)| Vector2::new(x, y)).collect(), true)));
    hatch.paths.push(path);
    hatch.common.layer = "Marks".into();
    paper(&mut doc, EntityType::Hatch(Box::new(hatch)));
    let scene = plot(&doc);
    assert_eq!(scene.strokes.len(), 4);
    for stroke in &scene.strokes {
        assert!(stroke.pattern.is_none() && (stroke.points[1].x - stroke.points[0].x).abs() > 19.9);
    }
}

#[test]
fn the_plot_uses_the_plot_bit_for_draw_order() {
    let mut doc = CadDocument::new();
    let triangle = |color| {
        let mut solid = Solid::triangle(Vector3::ZERO, Vector3::UNIT_X, Vector3::UNIT_Y);
        solid.common.color = color;
        EntityType::Solid(Box::new(solid))
    };
    let first = paper(&mut doc, triangle(Color::RED));
    let second = paper(&mut doc, triangle(Color::GREEN));
    let owner = doc.get_entity(first).unwrap().common().owner_handle;
    let mut table = SortEntitiesTable::for_block(owner);
    table.handle = doc.allocate_handle();
    table.add_entry(second, first);
    table.add_entry(first, second);
    doc.objects.insert(table.handle, ObjectType::SortEntitiesTable(table));
    for (setting, expected_top) in [(32, first), (4 | 16, second), (0, second)] {
        doc.header.sort_entities = setting;
        let scene = plot(&doc);
        let top = scene.fills.iter().filter(|f| [first, second].contains(&f.source.handle)).max_by_key(|f| f.order).unwrap();
        assert_eq!(top.source.handle, expected_top, "topmost solid at SORTENTS={setting}");
    }
}

#[test]
fn plot_attributes_follow_attmode() {
    let mut doc = CadDocument::new();
    block(&mut doc, "MARK");
    let mut insert = Insert::new("MARK", Vector3::ZERO);
    let mut visible = AttributeEntity::new("VISIBLE".into(), "H".into());
    visible.common.handle = doc.allocate_handle();
    visible.insertion_point.y = 10.0;
    let mut hidden = AttributeEntity::new("HIDDEN".into(), "H".into());
    hidden.common.handle = doc.allocate_handle();
    hidden.insertion_point.y = 20.0;
    hidden.flags.invisible = true;
    let (visible_handle, hidden_handle) = (visible.common.handle, hidden.common.handle);
    insert.attributes.extend([visible, hidden]);
    paper(&mut doc, EntityType::Insert(Box::new(insert)));
    for (mode, expected) in [(1, (true, false)), (0, (false, false)), (2, (true, true))] {
        doc.header.attribute_visibility = mode;
        let scene = plot(&doc);
        let shows = |handle| scene.strokes.iter().any(|s| s.source.handle == handle);
        assert_eq!((shows(visible_handle), shows(hidden_handle)), expected, "attribute marks at ATTMODE={mode}");
    }
}

#[test]
fn attribute_definitions_and_object_invisibility_have_separate_plot_rules() {
    let mut doc = CadDocument::new();
    let owner = block(&mut doc, "MARK");
    let mut visible = AttributeDefinition::constant("CONSTANT", "H");
    visible.common.owner_handle = owner;
    let visible = doc.add_entity(EntityType::AttributeDefinition(Box::new(visible))).unwrap();
    let mut hidden = AttributeDefinition::constant("HIDDEN", "H");
    hidden.common.owner_handle = owner;
    hidden.insertion_point.y = 10.0;
    hidden.flags.invisible = true;
    let hidden = doc.add_entity(EntityType::AttributeDefinition(Box::new(hidden))).unwrap();

    let mut standalone = AttributeDefinition::invisible("STANDALONE", "H");
    standalone.insertion_point.y = 20.0;
    let standalone = paper(&mut doc, EntityType::AttributeDefinition(Box::new(standalone)));
    let mut insert = Insert::new("MARK", Vector3::ZERO);
    let mut invisible = AttributeEntity::new("OBJECT".into(), "H".into());
    invisible.common.handle = doc.allocate_handle();
    invisible.common.invisible = true;
    invisible.insertion_point.y = 30.0;
    let invisible_handle = invisible.common.handle;
    insert.attributes.push(invisible);
    paper(&mut doc, EntityType::Insert(Box::new(insert)));

    let handles = [visible, hidden, standalone, invisible_handle];
    for (mode, expected) in [
        (0, [false, false, true, false]),
        (1, [true, false, true, false]),
        (2, [true, true, true, false]),
    ] {
        doc.header.attribute_visibility = mode;
        let scene = plot(&doc);
        let observed = handles.map(|handle| scene.strokes.iter().any(|s| s.source.handle == handle));
        assert_eq!(observed, expected, "constant, invisible constant, standalone definition, invisible object at ATTMODE={mode}");
    }
}
