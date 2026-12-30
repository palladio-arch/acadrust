//! Extended Data (XDATA) support
//!
//! Extended data is application-specific data that can be attached to entities.
//! It is stored in DXF files using group codes 1000-1071.

use crate::types::{Handle, Transform, Vector3};

/// Extended data value types
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum XDataValue {
    /// String value (group code 1000)
    String(String),
    /// Control string (group code 1002) - "{" or "}"
    ControlString(String),
    /// Layer name (group code 1003)
    LayerName(String),
    /// Binary data (group code 1004)
    BinaryData(Vec<u8>),
    /// Database handle (group code 1005)
    Handle(Handle),
    /// 3D point (group codes 1010, 1020, 1030)
    Point3D(Vector3),
    /// 3D position (group codes 1011, 1021, 1031)
    Position3D(Vector3),
    /// 3D displacement (group codes 1012, 1022, 1032)
    Displacement3D(Vector3),
    /// 3D direction (group codes 1013, 1023, 1033)
    Direction3D(Vector3),
    /// Real value (group code 1040)
    Real(f64),
    /// Distance (group code 1041)
    Distance(f64),
    /// Scale factor (group code 1042)
    ScaleFactor(f64),
    /// 16-bit integer (group code 1070)
    Integer16(i16),
    /// 32-bit integer (group code 1071)
    Integer32(i32),
}

/// An object whose record changed with a later version says in an older file
/// that it is in the older form, by a label and its value in its ACAD data:
/// without them AutoCAD refuses the drawing. They update the pair already
/// there, or go in as one unit ahead of the object's own values. In the newer
/// form the pair is taken out, as AutoCAD does.
pub(crate) fn mark_object_version(values: &mut Vec<XDataValue>, older: bool) {
    let label = XDataValue::String("AcDbSavedByObjectVersion".to_string());
    let pair = values.windows(2).position(|pair| {
        pair[0] == label && matches!(pair[1], XDataValue::Integer16(_))
    });
    match (pair, older) {
        (Some(index), true) => values[index + 1] = XDataValue::Integer16(0),
        (Some(index), false) => drop(values.drain(index..index + 2)),
        (None, true) => drop(values.splice(0..0, [label, XDataValue::Integer16(0)])),
        (None, false) => {}
    }
}

/// The number in the pair of [`mark_object_version`], in whichever record of
/// the ACAD data, and the index of that record.
pub(crate) fn version_mark(data: &ExtendedData) -> Option<(usize, i16)> {
    data.indices_of("ACAD").find_map(|index| {
        data.records()[index].values.windows(2).find_map(|pair| match pair {
            [XDataValue::String(label), XDataValue::Integer16(number)]
                if label == "AcDbSavedByObjectVersion" =>
            {
                Some((index, *number))
            }
            _ => None,
        })
    })
}

/// Extended data record for a single application
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExtendedDataRecord {
    /// Application name (from group code 1001)
    pub application_name: String,
    /// Extended data values
    pub values: Vec<XDataValue>,
}

impl ExtendedDataRecord {
    /// Create a new extended data record
    pub fn new(application_name: impl Into<String>) -> Self {
        Self {
            application_name: application_name.into(),
            values: Vec::new(),
        }
    }

    /// Add a value to the extended data
    pub fn add_value(&mut self, value: XDataValue) {
        self.values.push(value);
    }

    /// Get the number of values
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Check if the record is empty
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Extended data collection for an entity
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExtendedData {
    /// Extended data records, keyed by application name
    records: Records,
    /// Raw DWG EED blobs captured during DWG read, used for verbatim
    /// round-trip. Each tuple is (app_handle_value, raw_bytes).
    /// This field is ignored by the DXF reader/writer.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub raw_dwg_eed: Vec<(u64, Vec<u8>)>,
}

/// The records of a collection, boxed since most entities have none.
#[derive(Debug, Clone, Default)]
struct Records(Option<Box<HeldRecords>>);

#[derive(Debug, Clone, Default)]
struct HeldRecords {
    list: Vec<ExtendedDataRecord>,
    /// The records a caller took out, each by its application and its place
    /// among the first records of that application. The DWG writer tells by
    /// them which block each record left was read from. They have no part in
    /// comparing two collections, and `serde` leaves them out.
    taken_out: Vec<(String, usize)>,
    /// Whether the reader made the records from the blocks beside them. It does
    /// not for every part of an entity.
    is_decoded: bool,
    /// Whether the collection came with an entity that was added since: its
    /// blocks are those of another one and say nothing of an order.
    is_copied: bool,
}

impl Records {
    fn list(&self) -> &[ExtendedDataRecord] {
        self.0.as_deref().map_or(&[], |held| &held.list)
    }

    fn held(&mut self) -> &mut HeldRecords {
        self.0.get_or_insert_default()
    }
}

impl PartialEq for Records {
    fn eq(&self, other: &Self) -> bool {
        self.list() == other.list()
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Records {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.list().serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Records {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let list = Vec::<ExtendedDataRecord>::deserialize(deserializer)?;
        Ok(Self((!list.is_empty()).then(|| Box::new(HeldRecords { list, ..HeldRecords::default() }))))
    }
}

/// Registered application names are case-insensitive, as APPID table names are: a
/// drawing that passed through R14 spells `AcDbBlockRepETag` as `ACDBBLOCKREPETAG`.
pub(crate) fn same_application(a: &str, b: &str) -> bool {
    use crate::tables::upper_case;
    a == b || a.chars().map(upper_case).eq(b.chars().map(upper_case))
}

fn is_labeled_group(values: &[XDataValue]) -> bool {
    matches!(values.get(1), Some(XDataValue::ControlString(value)) if value == "{")
}

fn merge_modeled_values(values: &mut Vec<XDataValue>, modeled: &[XDataValue]) {
    if is_labeled_group(modeled) {
        let start = values.iter().position(|value| Some(value) == modeled.first());
        let end = start.and_then(|start| {
            let mut depth = 0;
            values.iter().enumerate().skip(start + 1).find_map(|(index, value)| {
                if let XDataValue::ControlString(value) = value {
                    if value == "{" {
                        depth += 1;
                    }
                    if value == "}" {
                        depth -= 1;
                        if depth == 0 {
                            return Some(index + 1);
                        }
                    }
                }
                None
            })
        });
        if let (Some(start), Some(end)) = (start, end) {
            values.splice(start..end, modeled.iter().cloned());
        } else {
            values.extend_from_slice(modeled);
        }
        return;
    }
    // A typeface and the flags of its font, which are the last such number.
    if let [text @ XDataValue::String(_), flags @ XDataValue::Integer32(_)] = modeled {
        let is_flags = |value: &XDataValue| matches!(value, XDataValue::Integer32(_));
        match values.iter().rposition(is_flags) {
            Some(last) => values[last] = flags.clone(),
            None => values.push(flags.clone()),
        }
        match values.iter().position(|value| matches!(value, XDataValue::String(_))) {
            Some(first) => values[first] = text.clone(),
            None => values.insert(0, text.clone()),
        }
        return;
    }
    let mut cursor = 0;
    for value in modeled {
        if let Some(offset) = values[cursor..]
            .iter()
            .position(|old| std::mem::discriminant(old) == std::mem::discriminant(value))
        {
            cursor += offset;
            values[cursor] = value.clone();
            cursor += 1;
        } else {
            values.push(value.clone());
            cursor = values.len();
        }
    }
}

/// Whether the values are the mark of an underlay definition that is not
/// loaded, a block of its own in its ACAD data.
pub(crate) fn is_unloaded_mark(values: &[XDataValue]) -> bool {
    matches!(values, [XDataValue::String(text)] if text.eq_ignore_ascii_case("NOLOAD"))
}

impl ExtendedData {
    /// Create a new extended data collection
    pub const fn new() -> Self {
        Self {
            records: Records(None),
            raw_dwg_eed: Vec::new(),
        }
    }

    /// Add a record to the collection
    pub fn add_record(&mut self, record: ExtendedDataRecord) {
        // Most entities carry one record: a plain push would reserve four.
        let records = &mut self.records.held().list;
        if records.is_empty() {
            records.reserve_exact(1);
        }
        records.push(record);
    }

    /// Insert a record, replacing the existing record for the same application.
    ///
    /// XDATA permits only one logical payload per registered application on an
    /// entity. Keeping this invariant here prevents callers from accidentally
    /// writing ambiguous duplicate records when metadata is edited repeatedly.
    pub fn upsert_record(&mut self, record: ExtendedDataRecord) {
        let index = self.indices_of(&record.application_name).next();
        match index {
            Some(index) => self.records_mut()[index] = record,
            None => self.add_record(record),
        }
    }

    // Update the modeled fields while retaining unrelated values owned by the app.
    pub(crate) fn merge_modeled_record(&mut self, replacement: &ExtendedDataRecord) {
        let mut record = self
            .remove_record(&replacement.application_name)
            .unwrap_or_else(|| ExtendedDataRecord::new(&replacement.application_name));
        merge_modeled_values(&mut record.values, &replacement.values);
        self.add_record(record);
    }

    /// As [`Self::merge_modeled_record`], but into the first record of several
    /// that `holds` such values, where it stands. If none does, a labeled group
    /// goes behind the values of the first, and others become a record of their
    /// own, so that they take no value's place.
    pub(crate) fn merge_modeled_in_place(
        &mut self,
        replacement: ExtendedDataRecord,
        holds: impl Fn(&[XDataValue]) -> bool,
    ) {
        let index = self
            .indices_of(&replacement.application_name)
            .find(|index| holds(&self.records()[*index].values))
            .or_else(|| {
                let mut all = self.indices_of(&replacement.application_name);
                all.next().filter(|_| is_labeled_group(&replacement.values))
            });
        match index {
            Some(index) => merge_modeled_values(&mut self.records_mut()[index].values, &replacement.values),
            None => self.add_record(replacement),
        }
    }

    fn take_out(&mut self, index: usize) -> ExtendedDataRecord {
        let held = self.records.held();
        let record = held.list.remove(index);
        let is_its = |name: &str| same_application(name, &record.application_name);
        // The records before it are of blocks still there.
        let before = held.list[..index].iter().filter(|other| is_its(&other.application_name)).count();
        let is_free = |place: &usize| held.taken_out.iter().any(|(name, taken)| taken == place && is_its(name));
        let place = (0..).filter(|place| !is_free(place)).nth(before);
        held.taken_out.extend(place.map(|place| (record.application_name.clone(), place)));
        record
    }

    /// The places of the records of an application that were taken out.
    pub(crate) fn taken_out<'a>(&'a self, application_name: &'a str) -> impl Iterator<Item = usize> + 'a {
        self.records
            .0
            .iter()
            .flat_map(|held| held.taken_out.iter())
            .filter(move |(name, _)| same_application(name, application_name))
            .map(|(_, place)| *place)
    }

    /// Say that the records are those of the blocks beside them.
    pub(crate) fn set_decoded(&mut self) {
        let held = self.records.held();
        held.is_decoded = true;
        held.is_copied = false;
    }

    /// Say that the entity which has the collection is a new one.
    pub(crate) fn set_copied(&mut self) {
        if let Some(held) = &mut self.records.0 {
            held.is_copied = held.is_decoded;
        }
    }

    pub(crate) fn is_copied(&self) -> bool {
        self.records.0.as_deref().is_some_and(|held| held.is_copied)
    }

    pub(crate) fn is_decoded(&self) -> bool {
        self.records.0.as_deref().is_some_and(|held| held.is_decoded)
    }

    /// Whether no record was taken out.
    pub(crate) fn has_all(&self) -> bool {
        self.records.0.as_deref().is_none_or(|held| held.taken_out.is_empty())
    }

    /// The values of the application's first record that has the label
    /// `record` has at its head, or else of its first, give way to `record`'s.
    pub(crate) fn replace_in_place(&mut self, record: ExtendedDataRecord) {
        let label = record.values.first().filter(|value| matches!(value, XDataValue::String(_)));
        let index = self
            .indices_of(&record.application_name)
            .find(|index| label.is_some_and(|label| self.records()[*index].values.contains(label)))
            .or_else(|| self.indices_of(&record.application_name).next());
        match index {
            Some(index) => self.records_mut()[index].values = record.values,
            None => self.add_record(record),
        }
    }

    /// Where the records of an application stand.
    pub(crate) fn indices_of<'a>(&'a self, application_name: &'a str) -> impl Iterator<Item = usize> + 'a {
        self.records()
            .iter()
            .enumerate()
            .filter(move |(_, record)| same_application(&record.application_name, application_name))
            .map(|(index, _)| index)
    }

    /// Insert a record before the application's record `ordinal`, or last.
    pub(crate) fn insert_record_of_application(&mut self, record: ExtendedDataRecord, ordinal: usize) {
        let index = self.indices_of(&record.application_name).nth(ordinal).unwrap_or(self.len());
        self.records.held().list.insert(index, record);
    }

    /// Remove and return the record owned by `application_name`.
    ///
    /// Of several stored blocks that an application has in a DWG and that
    /// decode, a save leaves out the one whose record was taken out. An only
    /// one is written again as the file had it: to take that out, take its
    /// bytes out of [`raw_dwg_eed`](Self::raw_dwg_eed) as well, as
    /// [`CadDocument::remove_object_xdata_record`](crate::CadDocument::remove_object_xdata_record)
    /// does.
    pub fn remove_record(&mut self, application_name: &str) -> Option<ExtendedDataRecord> {
        let index = self.indices_of(application_name).next()?;
        Some(self.take_out(index))
    }

    /// Get all records
    pub fn records(&self) -> &[ExtendedDataRecord] {
        self.records.list()
    }

    pub(crate) fn records_mut(&mut self) -> &mut [ExtendedDataRecord] {
        self.records.0.as_deref_mut().map_or(&mut [], |held| &mut held.list)
    }

    /// Get a record by application name
    pub fn get_record(&self, application_name: &str) -> Option<&ExtendedDataRecord> {
        self.records()
            .iter()
            .find(|r| same_application(&r.application_name, application_name))
    }

    /// Get the number of records
    pub fn len(&self) -> usize {
        self.records().len()
    }

    /// Check if the collection is empty
    pub fn is_empty(&self) -> bool {
        self.records().is_empty()
    }

    /// Clear all records
    ///
    /// The stored block of an application that has only one in a DWG is written
    /// again as the file had it, unless its bytes are taken out too: see
    /// [`remove_record`](Self::remove_record).
    pub fn clear(&mut self) {
        while !self.is_empty() {
            self.take_out(0);
        }
    }

    /// Carry the world-space values along when their entity is transformed,
    /// as AutoCAD does: a 1011 position takes the whole transform, a 1012
    /// displacement and a 1013 direction its linear part (the direction
    /// stays a unit vector), and a 1041 distance and 1042 scale factor its
    /// scale. Other values are left alone. Returns whether anything changed;
    /// the DWG writer then writes the edited records instead of the blobs
    /// read from the file. A caller that transforms an entity itself drops
    /// the entity's verbatim `raw_record` when this returns true, as
    /// `EntityType::translate` does.
    pub fn apply_transform(&mut self, transform: &Transform) -> bool {
        let scale = transform.matrix.to_matrix3().determinant().abs().cbrt();
        let mut changed = false;
        for record in self.records_mut() {
            for value in &mut record.values {
                let new = match value {
                    XDataValue::Position3D(p) => XDataValue::Position3D(transform.apply(*p)),
                    XDataValue::Displacement3D(d) => {
                        XDataValue::Displacement3D(transform.apply_rotation(*d))
                    }
                    XDataValue::Direction3D(d) => {
                        let moved = transform.apply_rotation(*d);
                        if moved.length() > f64::EPSILON {
                            XDataValue::Direction3D(moved.normalize())
                        } else {
                            continue;
                        }
                    }
                    XDataValue::Distance(v) => XDataValue::Distance(*v * scale),
                    XDataValue::ScaleFactor(v) => XDataValue::ScaleFactor(*v * scale),
                    _ => continue,
                };
                if new != *value {
                    *value = new;
                    changed = true;
                }
            }
        }
        changed
    }
}

impl ExtendedData {
    pub(crate) fn reservation_fields(&self) {
        let Self {
            records: _,
            raw_dwg_eed: _,
        } = self;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_with_world_xdata() -> crate::entities::EntityType {
        let mut line = crate::entities::Line::from_points(
            Vector3::new(100.0, 100.0, 0.0),
            Vector3::new(110.0, 100.0, 0.0),
        );
        let mut record = ExtendedDataRecord::new("MYAPP");
        record.add_value(XDataValue::String("tag".into()));
        record.add_value(XDataValue::Point3D(Vector3::new(1.0, 2.0, 0.0)));
        record.add_value(XDataValue::Position3D(Vector3::new(100.0, 100.0, 0.0)));
        record.add_value(XDataValue::Displacement3D(Vector3::new(1.0, 0.0, 0.0)));
        record.add_value(XDataValue::Direction3D(Vector3::new(1.0, 0.0, 0.0)));
        record.add_value(XDataValue::Distance(5.0));
        record.add_value(XDataValue::ScaleFactor(1.0));
        record.add_value(XDataValue::Real(5.0));
        line.common.extended_data.add_record(record);
        crate::entities::EntityType::Line(line)
    }

    fn values(entity: &crate::entities::EntityType) -> Vec<XDataValue> {
        entity.common().extended_data.records()[0].values.clone()
    }

    fn close(a: Vector3, b: Vector3) -> bool {
        (a - b).length() < 1e-9
    }

    #[test]
    fn move_carries_world_positions_only() {
        let mut entity = line_with_world_xdata();
        entity.translate(Vector3::new(50.0, 0.0, 0.0));
        let v = values(&entity);
        assert_eq!(v[1], XDataValue::Point3D(Vector3::new(1.0, 2.0, 0.0)));
        assert_eq!(
            v[2],
            XDataValue::Position3D(Vector3::new(150.0, 100.0, 0.0))
        );
        assert_eq!(
            v[3],
            XDataValue::Displacement3D(Vector3::new(1.0, 0.0, 0.0))
        );
        assert_eq!(v[5], XDataValue::Distance(5.0));
    }

    #[test]
    fn rotate_and_scale_carry_vectors_and_distances() {
        let mut entity = line_with_world_xdata();
        entity.rotate(Vector3::new(100.0, 100.0, 0.0), std::f64::consts::FRAC_PI_2);
        entity.apply_scaling_with_origin(
            Vector3::new(2.0, 2.0, 2.0),
            Vector3::new(100.0, 100.0, 0.0),
        );
        let v = values(&entity);
        let XDataValue::Position3D(p) = v[2] else {
            panic!()
        };
        assert!(close(p, Vector3::new(100.0, 100.0, 0.0)));
        let XDataValue::Displacement3D(d) = v[3] else {
            panic!()
        };
        assert!(close(d, Vector3::new(0.0, 2.0, 0.0)), "{d:?}");
        let XDataValue::Direction3D(d) = v[4] else {
            panic!()
        };
        assert!(close(d, Vector3::new(0.0, 1.0, 0.0)), "{d:?}");
        let XDataValue::Distance(d) = v[5] else {
            panic!()
        };
        assert!((d - 10.0).abs() < 1e-9);
        let XDataValue::ScaleFactor(f) = v[6] else {
            panic!()
        };
        assert!((f - 2.0).abs() < 1e-9);
        assert_eq!(v[7], XDataValue::Real(5.0));
    }

    #[test]
    fn mirror_carries_world_positions() {
        let mut entity = line_with_world_xdata();
        entity.mirror(Vector3::new(0.0, 0.0, 0.0), Vector3::new(0.0, 1.0, 0.0));
        let XDataValue::Position3D(p) = values(&entity)[2] else {
            panic!()
        };
        assert!(close(p, Vector3::new(-100.0, 100.0, 0.0)), "{p:?}");
    }

    #[test]
    fn test_xdata_record_creation() {
        let mut record = ExtendedDataRecord::new("MYAPP");
        assert_eq!(record.application_name, "MYAPP");
        assert!(record.is_empty());

        record.add_value(XDataValue::String("test".to_string()));
        assert_eq!(record.len(), 1);
    }

    #[test]
    fn test_xdata_collection() {
        let mut xdata = ExtendedData::new();
        assert!(xdata.is_empty());

        let mut record = ExtendedDataRecord::new("APP1");
        record.add_value(XDataValue::Real(1.23));
        xdata.add_record(record);

        assert_eq!(xdata.len(), 1);
        assert!(xdata.get_record("APP1").is_some());
        assert!(xdata.get_record("APP2").is_none());
    }

    #[test]
    fn a_single_record_allocates_one_slot() {
        // Most entities carry one XDATA record; a read of a large drawing
        // holds one `ExtendedData` per entity.
        let slots = |data: &ExtendedData| data.records.0.as_ref().map_or(0, |held| held.list.capacity());
        let mut added = ExtendedData::new();
        added.add_record(ExtendedDataRecord::new("APP1"));
        assert_eq!(slots(&added), 1);

        let mut upserted = ExtendedData::new();
        upserted.upsert_record(ExtendedDataRecord::new("APP1"));
        assert_eq!(slots(&upserted), 1);

        // Further records still grow amortized.
        added.add_record(ExtendedDataRecord::new("APP2"));
        added.add_record(ExtendedDataRecord::new("APP3"));
        assert_eq!(added.len(), 3);
        assert!(slots(&added) >= 3);
    }

    #[test]
    fn records_are_found_whatever_the_case_of_their_application_name() {
        let mut data = ExtendedData::new();
        let mut record = ExtendedDataRecord::new("ACDBBLOCKREPETAG");
        record.add_value(XDataValue::Integer16(1));
        data.add_record(record);

        assert!(data.get_record("AcDbBlockRepETag").is_some());
        data.upsert_record(ExtendedDataRecord::new("AcDbBlockRepETag"));
        assert_eq!(data.len(), 1);
        assert!(data.remove_record("acdbblockrepetag").is_some());
        assert!(data.is_empty());
    }
}
