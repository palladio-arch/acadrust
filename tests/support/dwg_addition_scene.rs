use std::f64::consts::PI;

use acadrust::entities::{
    Arc, AttachmentPoint, BoundaryEdge, BoundaryPath, Circle, CircularArcEdge, Hatch, Insert, Line,
    LineEdge, LwPolyline, MText, PolylineEdge,
};
use acadrust::tables::{AppId, BlockRecord, Layer, TableEntry};
use acadrust::types::BoundingBox3D;
use acadrust::xdata::{ExtendedDataRecord, XDataValue};
use acadrust::{CadDocument, Color, EntityType, Handle, Vector2, Vector3};

pub struct Addition {
    pub app: Handle,
    pub app_name: String,
    pub layers: [Handle; 2],
    pub layer_names: [String; 2],
    pub block: Handle,
    pub block_name: String,
    pub block_start: Handle,
    pub block_end: Handle,
    pub block_members: Vec<Handle>,
    pub model_members: Vec<Handle>,
    pub bounds: Option<BoundingBox3D>,
}

fn data(app: &str, kind: &str, id: usize) -> ExtendedDataRecord {
    let mut record = ExtendedDataRecord::new(app);
    for field in ["drawing.object/1", kind] {
        record.add_value(XDataValue::String(field.into()));
    }
    record.add_value(XDataValue::Integer32(id as i32));
    record
}

fn curved_fill(center: Vector2) -> EntityType {
    let mut path = BoundaryPath::external();
    path.add_edge(BoundaryEdge::CircularArc(CircularArcEdge {
        center,
        radius: 2.0,
        start_angle: 0.0,
        end_angle: PI,
        counter_clockwise: true,
    }));
    path.add_edge(BoundaryEdge::Line(LineEdge {
        start: Vector2::new(center.x - 2.0, center.y),
        end: Vector2::new(center.x + 2.0, center.y),
    }));
    let mut hatch = Hatch::solid();
    hatch.paths.push(path);
    EntityType::Hatch(Box::new(hatch))
}

fn block_members() -> [EntityType; 7] {
    [
        EntityType::Line(Line::from_coords(-4.0, 0.0, 0.0, 4.0, 0.0, 0.0)),
        EntityType::Line(Line::from_coords(0.0, -4.0, 0.0, 0.0, 4.0, 0.0)),
        EntityType::Circle(Circle::from_coords(0.0, 0.0, 0.0, 4.0)),
        EntityType::Arc(Arc::from_center_radius_angles(Vector3::ZERO, 3.0, 0.0, PI)),
        curved_fill(Vector2::new(-3.0, 1.0)),
        curved_fill(Vector2::new(3.0, 1.0)),
        EntityType::MText(Box::new(MText::with_value("A", Vector3::new(1.0, 1.0, 0.0)).with_height(1.0))),
    ]
}

pub const MODEL_LAYER_INDICES: [usize; 7] = [0, 0, 1, 1, 1, 1, 1];

fn model_members(block: &str, x: f64) -> [(EntityType, &'static str); 7] {
    let insert = |at, angle| EntityType::Insert(Box::new(Insert::new(block, Vector3::new(at, 100.0, 0.0))
        .with_uniform_scale(5.0).with_rotation(angle)));
    let edge = |y| EntityType::LwPolyline(LwPolyline::from_points(vec![Vector2::new(x, y), Vector2::new(x + 60.0, y)]));
    let mut path = BoundaryPath::external();
    path.add_edge(BoundaryEdge::Polyline(PolylineEdge::new(vec![
        Vector2::new(x, 0.0), Vector2::new(x + 60.0, 0.0),
        Vector2::new(x + 60.0, 20.0), Vector2::new(x, 20.0),
    ], true)));
    let mut hatch = Hatch::solid();
    hatch.common.color = Color::from_rgb(221, 81, 76);
    hatch.paths.push(path);
    let mut turned = MText::with_value("Height", Vector3::new(x + 30.0, 10.0, 0.0)).with_height(2.0).with_width(20.0);
    turned.attachment_point = AttachmentPoint::MiddleCenter;
    turned.rotation = PI / 2.0;
    turned.dwg_x_direction = Some(Vector3::UNIT_Y);
    let signs = MText::with_value("Rise \u{21a5} Fall \u{21a7}", Vector3::new(x, 25.0, 0.0)).with_height(2.0);
    [
        (insert(x + 25.0, 0.0), "symbol"),
        (insert(x + 75.0, PI / 2.0), "symbol"),
        (edge(0.0), "tray"),
        (edge(20.0), "tray"),
        (EntityType::Hatch(Box::new(hatch)), "tray"),
        (EntityType::MText(Box::new(turned)), "label"),
        (EntityType::MText(Box::new(signs)), "label"),
    ]
}

fn placed_box(entity: &EntityType, block: BoundingBox3D) -> BoundingBox3D {
    let mut bounds = entity.as_entity().bounding_box();
    if let EntityType::Insert(insert) = entity {
        let (sin, cos) = insert.rotation.sin_cos();
        for x in [block.min.x, block.max.x] {
            for y in [block.min.y, block.max.y] {
                for z in [block.min.z, block.max.z] {
                    let (x, y) = (x * insert.x_scale(), y * insert.y_scale());
                    bounds.expand_to_include(insert.insert_point + Vector3::new(
                        cos * x - sin * y, sin * x + cos * y, z * insert.z_scale(),
                    ));
                }
            }
        }
    }
    bounds
}

pub fn add(drawing: &mut CadDocument, round: usize) -> Addition {
    let app_name = format!("ADD_TEST_APP_{round}");
    let mut app = AppId::new(&app_name);
    app.set_handle(drawing.allocate_handle());
    let app_handle = app.handle();
    drawing.app_ids.add(app).unwrap();
    let layer_names = [format!("Add-Test-Symbols-{round}"), format!("Add-Test-Trays-{round}")];
    let layers = std::array::from_fn(|i| {
        let mut layer = Layer::new(&layer_names[i]);
        let handle = drawing.allocate_handle();
        layer.set_handle(handle);
        drawing.layers.add(layer).unwrap();
        handle
    });
    let block_name = format!("Add_Test_Symbol_{round}");
    let mut record = BlockRecord::new(&block_name);
    let block = drawing.allocate_handle();
    let block_start = drawing.allocate_handle();
    let block_end = drawing.allocate_handle();
    record.set_handle(block);
    record.block_entity_handle = block_start;
    record.block_end_handle = block_end;
    drawing.block_records.add(record).unwrap();
    drawing.set_object_xdata_record(block, data(&app_name, "definition", round));

    let mut block_bounds: Option<BoundingBox3D> = None;
    let block_members = block_members().into_iter().map(|mut entity| {
        let b = entity.as_entity().bounding_box();
        block_bounds = Some(block_bounds.map_or(b, |all| all.merge(&b)));
        entity.common_mut().owner_handle = block;
        entity.common_mut().color = Color::ByBlock;
        drawing.add_entity(entity).unwrap()
    }).collect();
    let block_bounds = block_bounds.unwrap();
    let mut bounds = None::<BoundingBox3D>;
    let x = [1_000_000.0, -1_000_000.0][round - 1];
    let model_members = model_members(&block_name, x).into_iter().enumerate().map(|(i, (mut entity, kind))| {
        let b = placed_box(&entity, block_bounds);
        bounds = Some(bounds.map_or(b, |all| all.merge(&b)));
        entity.common_mut().layer.clone_from(&layer_names[MODEL_LAYER_INDICES[i]]);
        entity.common_mut().extended_data.add_record(data(&app_name, kind, i));
        drawing.add_entity(entity).unwrap()
    }).collect();

    let lo = drawing.header.model_space_extents_min;
    let hi = drawing.header.model_space_extents_max;
    let has_extents = [lo.x, lo.y, lo.z, hi.x, hi.y, hi.z].iter().all(|c| c.abs() < 1e20)
        && lo.x <= hi.x && lo.y <= hi.y && lo.z <= hi.z;
    let bounds = has_extents.then(|| BoundingBox3D::new(lo, hi).merge(&bounds.unwrap()));
    if let Some(widened) = bounds {
        drawing.header.model_space_extents_min = widened.min;
        drawing.header.model_space_extents_max = widened.max;
    }
    let _audit = drawing.audit();
    Addition { app: app_handle, app_name, layers, layer_names, block, block_name, block_start, block_end, block_members, model_members, bounds }
}
