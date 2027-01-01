//! Common object-writing helpers
//!
//! These methods form the shared infrastructure for writing every DWG
//! object record: CRC wrapping, size encoding, entity/non-entity
//! preambles, extended-data emission, and handle-map registration.

use std::borrow::Cow;

use crate::document::DwgStatedForms;
use crate::io::dwg::crc;
use crate::io::dwg::dwg_reference_type::{DwgReferenceType, HandleRefForm};
use crate::io::dwg::dwg_stream_readers::object_reader::record_type_code;
use crate::io::dwg::library_eed;
use crate::io::dwg::standing_eed::{self, Standing, Unclaimed};
use crate::types::{Color, Handle, Transparency};

use super::stored_values::PartLineType;
use super::{DwgObjectWriter, EedCut, StoredHeader};

/// The type code of the format's own under which a save writes the records of
/// a class that the list of classes can have an entry for.
pub(crate) fn fixed_code_of_class(dxf_name: &str) -> Option<i16> {
    [("LAYOUT", OBJ_LAYOUT), ("ACDBPLACEHOLDER", OBJ_PLACEHOLDER)]
        .into_iter()
        .find_map(|(name, code)| dxf_name.eq_ignore_ascii_case(name).then_some(code))
}

/// Whether the list of classes can state the number of the records with this
/// type code.
pub(crate) fn is_of_class(type_code: i16) -> bool {
    type_code >= 500 || matches!(type_code, OBJ_LAYOUT | OBJ_PLACEHOLDER)
}

/// The order in which the applications of a record are written.
enum EedOrder<'a> {
    /// Of an object that was read: as the file had them, new ones last.
    Read(ObjectEedSource<'a>),
    /// Of a drawn entity that was read or made: the blocks in their places,
    /// then the records without one.
    InPlace,
    /// Of any other: the stored blocks nobody changed, then the records, then
    /// the applications given here, whose data says what fields of the object
    /// say. An application with several stored blocks keeps their places.
    New(Vec<u64>),
}

struct ObjectEedSource<'a> {
    raw: &'a [(u64, Vec<u8>)],
    decoded: &'a [crate::xdata::ExtendedDataRecord],
}

impl ObjectEedSource<'_> {
    /// For each of `read`, some of the raw blocks in their order, the index it
    /// has among them.
    fn places_of(&self, read: &[(u64, &[u8])]) -> Vec<Option<usize>> {
        let mut raw = self.raw.iter().enumerate();
        read.iter()
            .map(|(app, bytes)| {
                raw.find(|(_, (raw_app, raw_bytes))| raw_app == app && raw_bytes == bytes)
                    .map(|(index, _)| index)
            })
            .collect()
    }

    /// `places` are the indices among the raw blocks that `blocks` stand for,
    /// where known, and `is_known` says of which applications they are. A block
    /// of any other application goes to the first free place of its own.
    fn restore_order(
        &self,
        document: &crate::document::CadDocument,
        blocks: &mut [(u64, Cow<'_, [u8]>)],
        places: &mut [Option<usize>],
        is_known: impl Fn(u64) -> bool,
    ) {
        let decoded_handle = |record: &crate::xdata::ExtendedDataRecord| {
            document
                .app_ids
                .get(&record.application_name)
                .map(|app| app.handle.value())
        };
        let is_raw = |app| self.raw.iter().any(|(raw_app, _)| *raw_app == app);

        // Move one selected block per slot, leaving blocks that occur in
        // neither source list last in their existing writer order.
        let mut placed = 0;
        let mut place = |app: u64, raw_place: Option<usize>| {
            let index = blocks[placed..]
                .iter()
                .zip(&places[placed..])
                .position(|((candidate, _), held)| *candidate == app && *held == raw_place);
            if let Some(index) = index {
                blocks[placed..=placed + index].rotate_right(1);
                places[placed..=placed + index].rotate_right(1);
                placed += 1;
            }
        };

        let mut decoded = self.decoded;
        let mut defer_decoded = false;
        for (raw_index, (app, _)) in self.raw.iter().enumerate() {
            // A shared app closes the gap; raw-only blocks in that gap
            // have already been placed, so now place its decoded-only blocks.
            if !defer_decoded {
                if let Some(anchor) = decoded
                    .iter()
                    .position(|record| decoded_handle(record) == Some(*app))
                {
                    let mut crossed_anchor = false;
                    for (index, record) in decoded[..anchor].iter().enumerate() {
                        let Some(candidate) = decoded_handle(record) else {
                            continue;
                        };
                        if is_raw(candidate) {
                            crossed_anchor |= self.raw[raw_index + 1..]
                                .iter()
                                .any(|(raw_app, _)| *raw_app == candidate);
                        } else if crossed_anchor {
                            // The raw order wins when two anchors disagree.
                            // No slot fits this record; defer it and the rest
                            // of the decoded-only records in decoded order.
                            decoded = &decoded[index..];
                            defer_decoded = true;
                            break;
                        } else {
                            place(candidate, None);
                        }
                    }
                    if !defer_decoded {
                        decoded = &decoded[anchor + 1..];
                    }
                }
            }
            place(*app, is_known(*app).then_some(raw_index));
        }

        for app in decoded.iter().filter_map(decoded_handle) {
            if !is_raw(app) {
                place(app, None);
            }
        }
    }
}

// ── DWG fixed object-type codes ─────────────────────────────────────
/// Standard DWG object type codes for entities and table entries.
pub const OBJ_TEXT: i16 = 1;
pub const OBJ_ATTRIB: i16 = 2;
pub const OBJ_ATTDEF: i16 = 3;
pub const OBJ_BLOCK: i16 = 4;
pub const OBJ_ENDBLK: i16 = 5;
pub const OBJ_SEQEND: i16 = 6;
pub const OBJ_INSERT: i16 = 7;
pub const OBJ_MINSERT: i16 = 8;
pub const OBJ_VERTEX_2D: i16 = 10;
pub const OBJ_VERTEX_3D: i16 = 11;
pub const OBJ_VERTEX_MESH: i16 = 12;
pub const OBJ_VERTEX_PFACE: i16 = 13;
pub const OBJ_VERTEX_PFACE_FACE: i16 = 14;
pub const OBJ_POLYLINE_2D: i16 = 15;
pub const OBJ_POLYLINE_3D: i16 = 16;
pub const OBJ_ARC: i16 = 17;
pub const OBJ_CIRCLE: i16 = 18;
pub const OBJ_LINE: i16 = 19;
pub const OBJ_DIMENSION_ORDINATE: i16 = 20;
pub const OBJ_DIMENSION_LINEAR: i16 = 21;
pub const OBJ_DIMENSION_ALIGNED: i16 = 22;
pub const OBJ_DIMENSION_ANG_3PT: i16 = 23;
pub const OBJ_DIMENSION_ANG_2LN: i16 = 24;
pub const OBJ_DIMENSION_RADIUS: i16 = 25;
pub const OBJ_DIMENSION_DIAMETER: i16 = 26;
pub const OBJ_POINT: i16 = 27;
pub const OBJ_3DFACE: i16 = 28;
pub const OBJ_POLYLINE_PFACE: i16 = 29;
pub const OBJ_POLYLINE_MESH: i16 = 30;
pub const OBJ_SOLID: i16 = 31;
pub const OBJ_TRACE: i16 = 32;
pub const OBJ_TABLECONTENT: i16 = 105;
pub const OBJ_SHAPE: i16 = 33;
pub const OBJ_VIEWPORT: i16 = 34;
pub const OBJ_ELLIPSE: i16 = 35;
pub const OBJ_SPLINE: i16 = 36;
pub const OBJ_REGION: i16 = 37;
pub const OBJ_3DSOLID: i16 = 38;
pub const OBJ_BODY: i16 = 39;
pub const OBJ_RAY: i16 = 40;
pub const OBJ_XLINE: i16 = 41;
pub const OBJ_DICTIONARY: i16 = 42;
pub const OBJ_OLEFRAME: i16 = 43;
pub const OBJ_MTEXT: i16 = 44;
pub const OBJ_LEADER: i16 = 45;
pub const OBJ_TOLERANCE: i16 = 46;
pub const OBJ_MLINE: i16 = 47;
pub const OBJ_BLOCK_CONTROL: i16 = 48;
pub const OBJ_BLOCK_HEADER: i16 = 49;
pub const OBJ_LAYER_CONTROL: i16 = 50;
pub const OBJ_LAYER: i16 = 51;
pub const OBJ_STYLE_CONTROL: i16 = 52;
pub const OBJ_STYLE: i16 = 53;
pub const OBJ_LTYPE_CONTROL: i16 = 56;
pub const OBJ_LTYPE: i16 = 57;
pub const OBJ_VIEW_CONTROL: i16 = 60;
pub const OBJ_VIEW: i16 = 61;
pub const OBJ_UCS_CONTROL: i16 = 62;
pub const OBJ_UCS: i16 = 63;
pub const OBJ_VPORT_CONTROL: i16 = 64;
pub const OBJ_VPORT: i16 = 65;
pub const OBJ_APPID_CONTROL: i16 = 66;
pub const OBJ_APPID: i16 = 67;
pub const OBJ_DIMSTYLE_CONTROL: i16 = 68;
pub const OBJ_DIMSTYLE: i16 = 69;
pub const OBJ_VPENT_HDR_CONTROL: i16 = 70;
pub const OBJ_VPENT_HDR: i16 = 71;
pub const OBJ_GROUP: i16 = 72;
pub const OBJ_MLINESTYLE: i16 = 73;
pub const OBJ_OLE2FRAME: i16 = 74;
pub const OBJ_DUMMY: i16 = 75;
pub const OBJ_LONG_TRANSACTION: i16 = 76;

// Standard table-type fixed codes (77+)
pub const OBJ_LWPOLYLINE: i16 = 77; // standard fixed type in R14+
pub const OBJ_HATCH: i16 = 78; // standard fixed type

// Class-based (UNLISTED) entity types.
// These must ALWAYS be resolved via class_type_code(), never used directly.
// The values below are just fallbacks — never valid as fixed type codes.
pub const OBJ_IMAGE: i16 = -1; // UNLISTED: always use class number
pub const OBJ_MESH: i16 = -2; // UNLISTED: always use class number
pub const OBJ_MULTILEADER: i16 = -3; // UNLISTED: always use class number
pub const OBJ_SURFACE: i16 = -5; // UNLISTED: ACAD_SURFACE family
pub const OBJ_PDFUNDERLAY: i16 = -12; // UNLISTED: always use class number
pub const OBJ_DWFUNDERLAY: i16 = -13; // UNLISTED: always use class number
pub const OBJ_DGNUNDERLAY: i16 = -14; // UNLISTED: always use class number
pub const OBJ_HELIX: i16 = -15; // UNLISTED: always use class number
pub const OBJ_TABLE: i16 = -16; // UNLISTED: always use class number
pub const OBJ_LIGHT: i16 = -17; // UNLISTED: always use class number
pub const OBJ_ARC_DIMENSION: i16 = -18;
pub const OBJ_LARGE_RADIAL_DIMENSION: i16 = -19;
pub const OBJ_CAMERA: i16 = -20;
pub const OBJ_SECTIONOBJECT: i16 = -21;
pub const OBJ_ARCALIGNEDTEXT: i16 = -22;
pub const OBJ_RTEXT: i16 = -23;
pub const OBJ_GEOPOSITIONMARKER: i16 = -24;
pub const OBJ_NAVISWORKSMODEL: i16 = -25;
pub const OBJ_POINTCLOUD: i16 = -26;
pub const OBJ_POINTCLOUDEX: i16 = -27;
pub const OBJ_MPOLYGON: i16 = -28;
pub const OBJ_PROXY_ENTITY: i16 = 498;
pub const OBJ_PROXY_OBJECT: i16 = 499;
pub const OBJ_BLOCKVISIBILITYPARAMETER: i16 = 0x84;

// Fixed-type non-graphical objects (standard type codes from ODA spec)
pub const OBJ_XRECORD: i16 = 79; // 0x4F
pub const OBJ_PLACEHOLDER: i16 = 80; // 0x50
pub const OBJ_LAYOUT: i16 = 82; // 0x52 (R2004+; for R2004Pre use class number)

// Class-based (variable) non-graphical objects:
// These are UNLISTED in C# — for R2004+ the standard type code works,
// but for pre-R2004 they should use the DXF class number.
// We use the ODA-documented type codes that work for R2004+.
pub const OBJ_DICTIONARYWDFLT: i16 = 0x78; // 120 (class-based)
pub const OBJ_DICTIONARYVAR: i16 = 0x79; // 121
pub const OBJ_PLOTSETTINGS: i16 = 0x7A; // 122
pub const OBJ_MLEADERSTYLE: i16 = 0x7B; // 123
pub const OBJ_IMAGEDEF: i16 = 0x7C; // 124
pub const OBJ_IMAGEDEFREACTOR: i16 = 0x7D; // 125
pub const OBJ_SCALE: i16 = 0x7E; // 126
pub const OBJ_SORTENTSTABLE: i16 = 0x7F; // 127
pub const OBJ_RASTERVARIABLES: i16 = 0x80; // 128
pub const OBJ_DBCOLOR: i16 = 0x81; // 129
pub const OBJ_WIPEOUTVARIABLES: i16 = 0x82; // 130
pub const OBJ_GEODATA: i16 = 0x83; // 131 (class-based; sentinel fallback)
pub const OBJ_SPATIALFILTER: i16 = 0x86; // 134 (class-based; sentinel fallback)
pub const OBJ_PDFDEFINITION: i16 = 0x87; // 135 (class-based; sentinel fallback)
pub const OBJ_DWFDEFINITION: i16 = 0x88; // 136 (class-based; sentinel fallback)
pub const OBJ_DGNDEFINITION: i16 = 0x89; // 137 (class-based; sentinel fallback)

// ── Methods on DwgObjectWriter ──────────────────────────────────────
impl DwgObjectWriter<'_> {
    /// One header reference, in the form the record's own bytes used for
    /// it when one is carried.
    fn write_header_handle(
        &mut self,
        ref_type: DwgReferenceType,
        record: Handle,
        target: u64,
        stored: &mut StoredHeader,
    ) {
        match stored.take_form(target) {
            Some(form) => self.writer.write_handle_with_form(ref_type, record.value(), target, form),
            None => self.writer.write_handle(ref_type, target),
        }
    }

    pub(super) fn entity_linetype(&self, name: &str, original: Option<Handle>) -> Option<Handle> {
        let table = &self.document.line_types;
        let original = original.filter(|h| !h.is_null());
        let Some(named) = table.get(name) else {
            return original;
        };
        // An explicit handle can select another record of the same name, also
        // where that record was renamed since the read. A changed name still
        // takes precedence over a stale handle.
        if let Some(h) = original.filter(|h| *h != named.handle) {
            if table.iter().any(|lt| {
                lt.handle == h
                    && (crate::tables::normalize_name(&lt.name)
                        == crate::tables::normalize_name(&named.name)
                        || self.document.is_line_type_by_number(name, h))
            }) {
                return Some(h);
            }
        }
        (!named.handle.is_null()).then_some(named.handle)
    }

    // ── register_object ─────────────────────────────────────────────
    /// Finalise the current object record in `self.writer` and append it
    /// to the output stream, recording the handle→offset mapping.
    ///
    /// Record structure (per ODA spec §20.2):
    /// ```text
    /// [ModularShort(size)][R2010+: ModularChar(handle_bits)][merged_data][CRC16]
    /// ```
    ///
    /// **CRC-16** (seed `0xC0C1`) covers everything from the ModularShort
    /// through the end of `merged_data`.  ACAD validates this checksum
    /// on every object load ("Level 3" check).
    ///
    /// **Byte alignment**: The merged data from `merge()` is guaranteed
    /// byte-aligned (all three sub-streams are spear-shifted and the
    /// final output is flushed).  This is critical because the CRC-16
    /// operates on complete bytes.
    pub fn register_object(&mut self, handle: Handle) {
        // Duplicate-handle guard: a handle must appear in the object map exactly
        // once. If this one was already emitted (e.g. an xdictionary XRECORD
        // reached from two paths), drop this repeat — duplicate handles are a
        // hard integrity error ACAD's audit rejects.
        if !handle.is_null() && !self.registered_handles.insert(handle.value()) {
            self.eed_cut.take();
            self.writer.reset();
            self.pending_type_code = None;
            return;
        }

        self.refuse_cut_eed(handle);

        // 1. Merge all sub-streams → single byte buffer
        //    (handle_start_bits is recorded during merge by the merged writer)
        let data = self.writer.merge();

        // Verify the merged data is byte-aligned.  If this fires, the
        // merge function has a bug — partial bytes would corrupt the
        // CRC-16 and cause "Invalid Input" in ACAD.
        debug_assert!(
            !data.is_empty() || handle.is_null(),
            "register_object: merged data is empty for handle {:#X}",
            handle.value()
        );

        // 2. Compute handle-stream bit count for R2010+ MC header field.
        // Must be computed AFTER merge: handle_bits = total_bits - handle_start.
        // This matches C#: sizeb = (msmain.Length << 3) - SavedPositionInBits
        let handle_bits = if self.version.r2010_plus() {
            let total_bits = (data.len() as i64) * 8;
            let hstart = self.writer.handle_start_bits();
            debug_assert!(
                hstart >= 0 && hstart <= total_bits,
                "handle_start_bits ({}) out of range [0, {}]",
                hstart,
                total_bits
            );
            total_bits - hstart
        } else {
            0
        };

        // 3. Build output record
        let pos = self.output.len() as u32;

        // 3a. Size (modular short) — the merged data byte count.
        //     Per the ODA spec, this is the byte count of the data area
        //     (includes object data AND handle reference data).
        write_modular_short_bytes(&mut self.output, data.len());

        // 3b. R2010+: handle stream size in bits (modular char)
        if self.version.r2010_plus() {
            write_modular_char_bytes(&mut self.output, handle_bits as usize);
        }

        // 3c. Merged data (byte-aligned, complete object record)
        self.output.extend_from_slice(&data);

        // 4. CRC-16 over everything from `pos`:
        //    [MS(size)] [MC(handle_bits)] [merged_data]
        //    Seed 0xC0C1, no final XOR.  This is the per-object checksum
        //    that ACAD validates ("Level 3" object integrity check).
        let crc_val = crc::crc16(crc::CRC16_SEED, &self.output[pos as usize..]);
        self.output.extend_from_slice(&crc_val.to_le_bytes());

        // 5. Record handle → byte-offset mapping.
        //    These offsets are relative to the start of the AcDbObjects
        //    section data (which includes the 0x0DCA marker for R2004+).
        //    The Handles section (Object Map / Address Table) uses these
        //    offsets for handle → object lookup.
        if !handle.is_null() {
            self.handle_map.push((handle.value(), pos));
        }

        if let Some(type_code) = self.pending_type_code.take().filter(|code| is_of_class(*code)) {
            self.class_instance_counts.entry(type_code).or_default().anew += 1;
        }

        // 6. Reset per-object writer for the next object
        self.writer.reset();
    }

    /// Write a raw (pre-encoded) object record verbatim.
    ///
    /// Used for unknown entities that carry the original merged-stream
    /// bytes from the source file.  The raw data is the exact payload
    /// that was between `[ModularShort(size)]` and `[CRC16]` in the
    /// original file.  We re-frame it with a fresh MS prefix and CRC.
    pub fn register_raw_object(&mut self, handle: Handle, raw_data: &[u8], handle_bits: i64) {
        self.class_counts_complete = false;
        // Duplicate-handle guard (see register_object).
        if !handle.is_null() && !self.registered_handles.insert(handle.value()) {
            self.eed_cut.take();
            return;
        }
        // Its data can have been put into the form of another version.
        self.refuse_cut_eed(handle);
        let pos = self.output.len() as u32;

        // MS (size)
        write_modular_short_bytes(&mut self.output, raw_data.len());

        // R2010+: MC (handle bits) — reproduce the original value
        if self.version.r2010_plus() {
            write_modular_char_bytes(&mut self.output, handle_bits as usize);
        }

        // Merged data bytes
        self.output.extend_from_slice(raw_data);

        // CRC-16
        let crc_val = crc::crc16(crc::CRC16_SEED, &self.output[pos as usize..]);
        self.output.extend_from_slice(&crc_val.to_le_bytes());

        // Handle → offset mapping
        if !handle.is_null() {
            self.handle_map.push((handle.value(), pos));
        }

        let type_code = record_type_code(raw_data, self.dxf_version);
        if is_of_class(type_code) {
            self.class_instance_counts.entry(type_code).or_default().copied += 1;
        }

        // No need to reset writer — we didn't use it
    }

    /// [`Self::register_raw_object`] for an entity of a block. Before R2004
    /// its record names its neighbours, which may not be the source file's.
    pub(super) fn register_raw_entity(&mut self, handle: Handle, raw_data: &[u8], handle_bits: i64) {
        let relinked = if self.version.r2004_plus() {
            None
        } else {
            let link = |link: Option<Handle>| link.map_or(0, |handle| handle.value());
            super::entity_chain::relinked(
                raw_data,
                self.version,
                self.dxf_version,
                link(self.prev_handle),
                link(self.next_handle),
            )
        };
        self.register_raw_object(handle, relinked.as_deref().unwrap_or(raw_data), handle_bits);
    }

    /// The bytes and handle-stream bit count of the record `write` registers
    /// for `handle`, `None` when it registers none or a record that it writes
    /// cannot hold its extended data.
    pub(crate) fn encode_record(
        &mut self,
        handle: Handle,
        write: impl FnOnce(&mut Self),
    ) -> Option<(Vec<u8>, i64)> {
        let known = self.handle_map.len();
        self.refused_eed.clear();
        write(self);
        if !self.refused_eed.is_empty() {
            return None;
        }
        let (_, start) = *(self.handle_map.get(known..)?.iter())
            .find(|(written, _)| *written == handle.value())?;
        let mut record = self.output.get(start as usize..)?;
        let mut size = 0usize;
        for shift in (0..).step_by(15) {
            let (word, rest) = record.split_first_chunk::<2>()?;
            let word = u16::from_le_bytes(*word);
            record = rest;
            size |= usize::from(word & 0x7FFF) << shift;
            if word & 0x8000 == 0 {
                break;
            }
        }
        let mut handle_bits = 0i64;
        if self.version.r2010_plus() {
            for shift in (0..).step_by(7) {
                let (byte, rest) = record.split_first()?;
                record = rest;
                handle_bits |= i64::from(byte & 0x7F) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
            }
        }
        Some((record.get(..size)?.to_vec(), handle_bits))
    }

    // ── write_common_data ───────────────────────────────────────────
    /// Object type + handle + extended-data preamble shared by
    /// every object (entities AND non-graphical objects).
    pub fn write_common_data(
        &mut self,
        type_code: i16,
        handle: Handle,
        xdata: &crate::xdata::ExtendedData,
    ) {
        self.pending_type_code = Some(type_code);
        // Object type (BS or MC depending on version)
        self.writer.write_object_type(type_code);

        // R2000..R2007: save position for deferred size field
        if self.version.r2000_plus() && !self.version.r2010_plus() {
            self.writer.save_position_for_size();
        }

        // Handle (absolute)
        self.writer
            .main_mut()
            .write_handle_undefined(handle.value());

        // Extended data
        self.write_extended_data(xdata);
    }

    /// Resolve an entity's layer name to the handle to write.
    ///
    /// An entity's layer is a *required* hard pointer: a NULL value leaves an
    /// invalid drawing (issue #80). A name can
    /// fail to resolve when the caller set `common.layer` to a layer that was
    /// never added, or renamed a layer in place so the entities still carry the
    /// old name. Fall back to layer "0", which every drawing has and which
    /// cannot be renamed or deleted, so the reference stays resolvable.
    ///
    /// Every entity asks, and a table lookup normalizes the name into a new
    /// string, so the answer is kept per name as written: the document is
    /// borrowed for the whole write and cannot change under the cache.
    fn entity_layer_handle(&mut self, layer: &str) -> Handle {
        if let Some(&handle) = self.entity_layer_handles.get(layer) {
            return handle;
        }
        let handle = self.resolve_entity_layer_handle(layer);
        self.entity_layer_handles.insert(layer.to_owned(), handle);
        handle
    }

    fn resolve_entity_layer_handle(&self, layer: &str) -> Handle {
        if let Some(entry) = self.document.layers.get(layer) {
            if !entry.handle.is_null() {
                return entry.handle;
            }
        }
        self.document
            .layers
            .get("0")
            .map(|entry| entry.handle)
            .unwrap_or(Handle::NULL)
    }

    // ── write_common_entity_data ────────────────────────────────────
    /// Full preamble for an entity: type code, handle, xdata, graphic
    /// flag, entity mode, reactors/xdic, layer/linetype, colour,
    /// line-weight, prev/next entity chain.
    ///
    /// Field order must match the C# reference exactly because both the
    /// main-stream and handle-stream are order-sensitive.
    #[expect(clippy::too_many_arguments, reason = "public API: one argument per common entity field it writes; grouping them would break callers")]
    pub fn write_common_entity_data(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        layer: &str,
        color: &Color,
        line_weight: &crate::types::LineWeight,
        transparency: &Transparency,
        invisible: bool,
        linetype_scale: f64,
        linetype: &str,
        linetype_handle: &Option<Handle>,
        xdata: &crate::xdata::ExtendedData,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        graphic_data: Option<&[u8]>,
        // DWG round-trip fields (None = use defaults/computed)
        entity_mode_override: Option<u8>,
        material_flags: u8,
        material_handle: &Option<Handle>,
        shadow_flags: u8,
        plotstyle_flags: u8,
        plotstyle_handle: &Option<Handle>,
        color_book_handle: &Option<Handle>,
        full_visual_style_handle: &Option<Handle>,
        face_visual_style_handle: &Option<Handle>,
        edge_visual_style_handle: &Option<Handle>,
    ) {
        // Folded child records keep independent display or stroke overrides in
        // `folded_records` only where they differed from the parent on read.
        // New children, reused handles, edited parents and cross-version writes
        // fall through to the caller's derived values. Where the child's own
        // record is at hand, it has all of these values and more.
        let folded = if matches!(type_code, OBJ_VERTEX_2D | OBJ_VERTEX_3D | OBJ_SEQEND)
            && self.document.dwg_source_version == Some(self.dxf_version)
            && !handle.is_null()
        {
            self.document
                .folded_records
                .get(&handle)
                .filter(|record| record.owner == owner_handle && record.kind == type_code)
                .filter(|_| self.document.is_read_owner(owner_handle))
        } else {
            None
        };
        let color = folded.and_then(|record| record.color.as_ref()).unwrap_or(color);
        let line_weight = folded
            .and_then(|record| record.line_weight.as_ref())
            .unwrap_or(line_weight);
        let invisible = folded.and_then(|record| record.invisible).unwrap_or(invisible);
        let linetype_scale = folded
            .and_then(|record| record.linetype_scale)
            .unwrap_or(linetype_scale);
        let (linetype, linetype_handle) = match folded.and_then(|record| record.linetype.as_ref()) {
            Some((name, lt_handle)) if type_code == OBJ_SEQEND => (name.as_str(), lt_handle),
            _ => (linetype, linetype_handle),
        };

        // What the record that this one was read from says beside the fields.
        // One of the toolset hands over a header of its own.
        let records = self.records_read.clone().filter(|_| self.pending_stored_header.is_none());
        let read = records.as_deref().and_then(|records| records.record(type_code, handle, owner_handle));
        let row = records.as_deref().filter(|records| records.is_row);
        let gone = row.and(read).map(|read| self.gone_from(read)).unwrap_or_default();
        let is_left = |named: &Handle| !gone.contains(named);
        let is_folded = matches!(type_code, OBJ_VERTEX_2D | OBJ_VERTEX_3D | OBJ_SEQEND);
        let part =
            row.zip(read).filter(|_| is_folded).map(|(row, read)| self.part_values(row, read));
        let part = part.as_ref();
        let color = part.map_or(color, |part| &part.color);
        let color_book_handle = part.map_or(color_book_handle, |part| &part.book);
        let transparency = part.map_or(transparency, |part| &part.transparency);
        let linetype_scale = part.map_or(linetype_scale, |part| part.linetype_scale);
        let invisible = part.map_or(invisible, |part| part.invisible);
        let line_weight = part.and_then(|part| part.line_weight.as_ref()).unwrap_or(line_weight);
        let (material_flags, material_handle) =
            part.map_or((material_flags, material_handle), |part| (part.material.0, &part.material.1));
        let shadow_flags = part.map_or(shadow_flags, |part| part.shadow);
        let (plotstyle_flags, plotstyle_handle) = part
            .map_or((plotstyle_flags, plotstyle_handle), |part| (part.plot_style.0, &part.plot_style.1));
        let plotstyle_flags = if plotstyle_flags == 0b11 && !plotstyle_handle.as_ref().is_none_or(is_left) {
            0b00
        } else {
            plotstyle_flags
        };
        let [full_visual_style_handle, face_visual_style_handle, edge_visual_style_handle] =
            part.map_or(
                [*full_visual_style_handle, *face_visual_style_handle, *edge_visual_style_handle],
                |part| part.visual_styles,
            );
        let mut stated_line_type = None;
        let (linetype, linetype_handle) = match (part.map(|part| &part.line_type), row) {
            (Some(PartLineType::Owners), Some(row)) => {
                (row.line_type.0.as_str(), &row.line_type.1)
            }
            (Some(PartLineType::Stated(flags, named)), _) => {
                stated_line_type = Some((*flags, *named));
                (linetype, linetype_handle)
            }
            // A field with the number of a line type that is gone. A mesh's
            // corner then has the one of its mesh, any other the layer's.
            (_, Some(row)) if self.is_line_type_gone(linetype, *linetype_handle) => {
                if type_code == OBJ_VERTEX_MESH {
                    (row.line_type.0.as_str(), &row.line_type.1)
                } else {
                    ("", &None)
                }
            }
            _ => (linetype, linetype_handle),
        };

        // ── MAIN + HANDLE: shared preamble (type + handle + xdata) ──
        self.write_common_data(type_code, handle, xdata);

        // ── MAIN: graphic presence flag + optional graphic bytes ──
        let has_graphic = graphic_data.is_some();
        self.writer.write_bit(has_graphic);
        if let Some(gdata) = graphic_data {
            // R2010+: BLL (Bit Long Long); pre-R2010: RL (Raw Long)
            let gsize = gdata.len() as i64;
            if self.version.r2010_plus() {
                self.writer.write_bit_long_long(gsize);
            } else {
                self.writer.write_raw_long(gsize as i32);
            }
            for &b in gdata {
                self.writer.write_byte(b);
            }
        }

        // ── MAIN: R13-R14 save position for size ──
        if self.version.r13_14_only() {
            self.writer.save_position_for_size();
        }

        // ── MAIN: entity mode (2 bits) ──
        // Explicit ownership (0) stays 0 so an ATTRIB under a paper-space
        // INSERT keeps its owner. Implicit modes must match that owner.
        let entmode = match entity_mode_override {
            Some(0) => 0,
            Some(mode) if owner_handle.is_null() => mode,
            _ => self.get_entity_mode(&owner_handle),
        };
        self.writer.write_2bits(entmode);
        let mut stored = self.pending_stored_header.take().unwrap_or_default();

        // ── HANDLE: owner (if entmode == 0) ──
        if entmode == 0 {
            self.write_header_handle(
                DwgReferenceType::SoftPointer,
                handle,
                owner_handle.value(),
                &mut stored,
            );
        }

        // ── MAIN + HANDLE: reactors + xdic ──
        // Reactor count (MAIN) — dangling reactors dropped (see `live_handles`)
        let mut reactors = self.written_members(handle, super::DwgList::EntityReactors, reactors);
        reactors.retain(is_left);
        self.writer.write_bit_long(reactors.len() as i32);
        // Reactor handles (HANDLE)
        for r in &reactors {
            self.write_header_handle(
                DwgReferenceType::SoftPointer,
                handle,
                r.value(),
                &mut stored,
            );
        }

        // Filter entity xdic handle: only keep it if the referenced dictionary
        // is actually WRITTEN. `contains_key` is not enough — a dictionary that
        // is present in the document but dropped on this save (e.g. an AEC/
        // version-locked object) would leave a dangling handle that ACAD's
        // reader rejects (the object reads as improperly read / erased).
        let effective_entity_xdic = xdictionary_handle
            .filter(|xdic| !xdic.is_null() && is_left(xdic) && self.is_writable_object(xdic));

        // R2004+: no-xdic flag (MAIN) + conditional xdic handle (HANDLE)
        // Pre-R2004: always write xdic handle (0 if none)
        if self.version.r2004_plus() {
            self.writer.write_bit(effective_entity_xdic.is_none());
            // Xdic handle (HANDLE) — only if present
            if let Some(xdic) = effective_entity_xdic {
                self.write_header_handle(
                    DwgReferenceType::HardOwnership,
                    handle,
                    xdic.value(),
                    &mut stored,
                );
            }
        } else {
            // Pre-R2004: always write xdic handle (0 if none)
            let xdic_val = effective_entity_xdic.map(|h| h.value()).unwrap_or(0);
            self.write_header_handle(DwgReferenceType::HardOwnership, handle, xdic_val, &mut stored);
        }

        // Enqueue extension dictionary so its object is written later
        if let Some(xdic) = effective_entity_xdic {
            if !xdic.is_null() {
                self.object_queue.push_back(xdic);
            }
        }

        // R2013+: the data-store flag is present in every entity header. The
        // modeler writer sets it immediately before this call.
        let own_mark = self.pending_has_ds_data.take();
        if self.version.r2013_plus(self.dxf_version) {
            let has_ds = own_mark.unwrap_or_else(|| {
                self.has_kept_store_data(handle) && self.is_noted_record(handle, owner_handle)
            });
            self.writer.write_bit(has_ds);
        }

        // ── R13-R14 only: layer + linetype ──
        if self.version.r13_14_only() {
            // Layer handle (HANDLE: hard pointer)
            let layer_h = self.entity_layer_handle(layer);
            self.write_header_handle(DwgReferenceType::HardPointer, handle, layer_h.value(), &mut stored);

            let lt_lower = linetype.to_ascii_lowercase();
            let resolved_linetype = self.entity_linetype(linetype, *linetype_handle);
            let has_preserved_handle = linetype_handle.filter(|handle| !handle.is_null()).is_some();
            let is_bylayer =
                (lt_lower == "bylayer" || lt_lower.is_empty()) && !has_preserved_handle;
            self.writer.write_bit(is_bylayer);
            if !is_bylayer {
                self.write_header_handle(
                    DwgReferenceType::HardPointer,
                    handle,
                    resolved_linetype.unwrap_or(Handle::NULL).value(),
                    &mut stored,
                );
            }
        }

        // ── R13-R2000 (pre-R2004): Nolinks + prev/next entity chain ──
        // In R13/R14/R2000, entities in a block form a doubly-linked list.
        // NOLINKS bit = 1 means handles are sequential (reader infers
        // prev = handle-1, next = handle+1) and prev/next handles are omitted.
        // NOLINKS bit = 0 means prev/next handles are written explicitly.
        if !self.version.r2004_plus() {
            let prev_h = self.prev_handle.unwrap_or(Handle::NULL);
            let next_h = self.next_handle.unwrap_or(Handle::NULL);
            let has_links = !prev_h.is_null()
                && prev_h.value() == handle.value().wrapping_sub(1)
                && !next_h.is_null()
                && next_h.value() == handle.value().wrapping_add(1);

            // MAIN: Nolinks bit (true = sequential, reader infers prev/next)
            self.writer.write_bit(has_links);

            // HANDLE: prev + next entity handles only when NOT sequential
            if !has_links {
                self.write_header_handle(DwgReferenceType::SoftPointer, handle, prev_h.value(), &mut stored);
                self.write_header_handle(DwgReferenceType::SoftPointer, handle, next_h.value(), &mut stored);
            }
        }

        // ── MAIN: Color (EnColor) ──
        if self.version.r2000_plus() {
            let color_book_handle = if self.version.r2004_plus() {
                color_book_handle.filter(|handle| {
                    !handle.is_null() && is_left(handle) && self.is_writable_object(handle)
                })
            } else {
                None
            };
            match read.and_then(|read| read.color(color, color_book_handle)) {
                Some((long, beside)) => {
                    self.writer.write_en_color_stored(long, beside, transparency);
                }
                None => {
                    let is_book_color = color_book_handle.is_some();
                    let index = match &stored.true_color_index {
                        Some((stored, index)) if stored == color => *index,
                        // Searched only where the record has a place for it.
                        _ if self.version.r2004_plus() && !is_book_color => {
                            self.new_color_index(color, handle, owner_handle)
                        }
                        _ => 0,
                    };
                    self.writer.write_en_color_with_index(color, transparency, is_book_color, index);
                }
            }
            if let Some(book) = color_book_handle {
                self.write_header_handle(DwgReferenceType::HardPointer, handle, book.value(), &mut stored);
                self.object_queue.push_back(book);
            }
        } else {
            // R13-R14: colour as CMC
            self.writer.write_cm_color(color);
        }

        // ── MAIN: Linetype scale ──
        self.writer.write_bit_double(linetype_scale);

        // ── R13-R14 only: invisibility + early return ──
        // Bit 0 is entity visibility. The bool does not carry the other bits.
        if self.version.r13_14_only() {
            self.writer.write_bit_short(if invisible { 1 } else { 0 });
            return;
        }

        // ── R2000+: Layer handle (HANDLE: hard pointer) ──
        let layer_h = part
            .and_then(|part| part.layer)
            .unwrap_or_else(|| self.entity_layer_handle(layer));
        self.write_header_handle(DwgReferenceType::HardPointer, handle, layer_h.value(), &mut stored);

        // ── MAIN: Linetype flags ──
        // 00 = bylayer, 01 = byblock, 10 = continuous, 11 = handle present
        let lt_lower = linetype.to_ascii_lowercase();
        let resolved_linetype = self.entity_linetype(linetype, *linetype_handle);
        let has_preserved_handle = linetype_handle.filter(|handle| !handle.is_null()).is_some();
        let is_builtin = lt_lower == "bylayer"
            || lt_lower.is_empty()
            || lt_lower == "byblock"
            || lt_lower == "continuous";
        if let Some((flags, named)) = stated_line_type {
            self.writer.write_2bits(flags);
            if flags == 0b11 {
                self.write_header_handle(DwgReferenceType::HardPointer, handle, named.value(), &mut stored);
            }
        } else if let Some(resolved) = resolved_linetype.filter(|_| has_preserved_handle || !is_builtin) {
            self.writer.write_2bits(0b11);
            self.write_header_handle(
                DwgReferenceType::HardPointer,
                handle,
                resolved.value(),
                &mut stored,
            );
        } else if lt_lower == "bylayer" || lt_lower.is_empty() {
            self.writer.write_2bits(0b00);
        } else if lt_lower == "byblock" {
            self.writer.write_2bits(0b01);
        } else if lt_lower == "continuous" {
            self.writer.write_2bits(0b10);
        } else {
            // Named linetype — write handle
            self.writer.write_2bits(0b11);
            let lt_handle = resolved_linetype.unwrap_or(Handle::NULL);
            self.write_header_handle(DwgReferenceType::HardPointer, handle, lt_handle.value(), &mut stored);
        }

        // Native reC/b2007..b2018 DATA order: material BB, shadow RC,
        // plotstyle BB. Use the native order where ODA §20.4.1 differs;
        // handle references still follow ODA §20.4.2.
        if self.version.r2007_plus() {
            let material_handle = material_handle
                .filter(|handle| is_left(handle) && self.is_writable_object(handle))
                .filter(|handle| self.is_still_of_kind(handle, |object| matches!(object, crate::objects::ObjectType::Material(_))));
            let material_flags = if material_flags == 0b11 && material_handle.is_none() {
                0b00
            } else {
                material_flags
            };
            // Material flags BB
            self.writer.write_2bits(material_flags);
            if material_flags == 0b11 {
                if let Some(mh) = material_handle {
                    self.write_header_handle(DwgReferenceType::HardPointer, handle, mh.value(), &mut stored);
                } else {
                    self.writer.write_handle(DwgReferenceType::HardPointer, 0);
                }
            }
            // Shadow flags RC
            self.writer.write_byte(shadow_flags);
        }

        // ── R2000+: Plotstyle flags ──
        self.writer.write_2bits(plotstyle_flags);
        if plotstyle_flags == 0b11 {
            if let Some(ph) = plotstyle_handle {
                self.write_header_handle(DwgReferenceType::HardPointer, handle, ph.value(), &mut stored);
            } else {
                self.writer.write_handle(DwgReferenceType::HardPointer, 0);
            }
        }

        // ── R2010+: visual-style override handles ──
        if self.version.r2010_plus() {
            let styles = [full_visual_style_handle, face_visual_style_handle, edge_visual_style_handle];
            for style in styles {
                let style = style.filter(|handle| {
                    !handle.is_null()
                        && is_left(handle)
                        && self.is_writable_object(handle)
                        && self.is_still_of_kind(handle, |object| matches!(object, crate::objects::ObjectType::VisualStyle(_)))
                });
                self.writer.write_bit(style.is_some());
                if let Some(style) = style {
                    self.write_header_handle(DwgReferenceType::HardPointer, handle, style.value(), &mut stored);
                    self.object_queue.push_back(style);
                }
            }
        }

        // ── MAIN: Invisibility ──
        let invisibility = read.map_or(i16::from(invisible), |read| read.invisibility(invisible));
        self.writer.write_bit_short(invisibility);

        // ── R2000+: Lineweight (5-bit DWG index) ──
        let stated = || {
            self.stated_forms()
                .filter(|_| *line_weight == crate::types::LineWeight::ByLayer)
                .and_then(|forms| forms.line_weights.get(&handle).copied())
                .filter(|_| self.is_noted_record(handle, owner_handle))
        };
        let number = read
            .and_then(|read| read.line_weight(*line_weight))
            .or_else(stated)
            .unwrap_or_else(|| line_weight.to_dwg_index());
        self.writer.write_byte(number);
    }

    /// How the records of the drawing stated what they state, for a save in
    /// the format that it was read in.
    pub(super) fn stated_forms(&self) -> Option<&DwgStatedForms> {
        (self.document.dwg_source_version == Some(self.dxf_version))
            .then_some(&self.document.dwg_stated_forms)
    }

    // ── write_common_non_entity_data ────────────────────────────────
    /// Preamble for non-entity objects: type code, handle,
    /// owner handle, reactors, xdictionary.
    pub fn write_common_non_entity_data(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
    ) {
        self.write_common_non_entity_data_eed(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            Vec::new(),
        );
    }

    /// Build the `AcadAnnotative` EED block `(app_handle, bytes)` for a style
    /// record, or `None` when it isn't annotative (or the `AcadAnnotative`
    /// appid is missing). Encodes `AnnotativeData { 1 <flag> }` per the ODA EED
    /// spec, using the version's string width.
    pub fn annotative_eed_block(&self, annotative: bool) -> Option<(u64, Vec<u8>)> {
        if !annotative {
            return None;
        }
        let app = self.document.app_ids.get("AcadAnnotative")?;
        let bytes = crate::io::dwg::annotative_eed::encode(self.version.r2007_plus(), annotative);
        Some((app.handle.value(), bytes))
    }

    pub(super) fn annotative_eed_block_for_handle(
        &self,
        handle: Handle,
        annotative: bool,
    ) -> Option<(u64, Vec<u8>)> {
        let stored = self.existing_xdata_records(handle, "AcadAnnotative");
        let stored = library_eed::annotative_among(stored.iter().map(AsRef::as_ref));
        // A caller's own data gives way to the style's mark in any case.
        if stored.unwrap_or(false) == annotative
            && (stored.is_none() || self.has_stored_eed(handle, "AcadAnnotative"))
        {
            return None;
        }
        let app = self.document.app_ids.get("AcadAnnotative")?;
        let bytes = crate::io::dwg::annotative_eed::encode(self.version.r2007_plus(), annotative);
        Some((app.handle.value(), bytes))
    }

    /// The ACAD data of an object with the pair of `mark_object_version`, or
    /// without it, encoded; nothing when there is none to take out, and where
    /// the data stays as it was read.
    pub(super) fn object_version_mark(&self, handle: Handle, older: bool) -> Vec<(u64, Vec<u8>)> {
        let data = self.document.object_xdata(handle);
        if self.document.keeps_version_mark(self.dxf_version, handle, data) {
            return Vec::new();
        }
        let marked = data.and_then(|data| {
            crate::xdata::version_mark(data).map(|(index, _)| data.records()[index].values.clone())
        });
        let own = marked
            .or_else(|| self.existing_xdata_values(handle, "ACAD"))
            .unwrap_or_default();
        let mut acad = crate::xdata::ExtendedDataRecord::new("ACAD");
        acad.values = own.clone();
        crate::xdata::mark_object_version(&mut acad.values, older);
        if !older && standing_eed::are_same_values(&acad.values, &own) {
            return Vec::new();
        }
        self.encode_xdata_record(&acad).into_iter().collect()
    }

    /// As `object_version_mark`, for the common data of an entity.
    pub(super) fn entity_version_mark<'c>(
        &self,
        common: &'c crate::entities::EntityCommon,
        older: bool,
    ) -> Cow<'c, crate::entities::EntityCommon> {
        let data = &common.extended_data;
        if self.document.keeps_version_mark(self.dxf_version, common.handle, Some(data)) {
            return Cow::Borrowed(common);
        }
        let index = crate::xdata::version_mark(data)
            .map(|(index, _)| index)
            .or_else(|| data.indices_of("ACAD").next());
        let own = match index {
            Some(index) => data.records()[index].values.clone(),
            None => self
                .decoded_raw_eed(&data.raw_dwg_eed, "ACAD")
                .unwrap_or_default(),
        };
        let mut acad = crate::xdata::ExtendedDataRecord::new("ACAD");
        acad.values = own.clone();
        crate::xdata::mark_object_version(&mut acad.values, older);
        if !older && standing_eed::are_same_values(&acad.values, &own) {
            return Cow::Borrowed(common);
        }
        // The other blocks of the application stay.
        let mut made = common.clone();
        match index {
            Some(index) => made.extended_data.records_mut()[index] = acad,
            None => made.extended_data.add_record(acad),
        }
        Cow::Owned(made)
    }

    /// The applications whose data the writer makes from fields of an object,
    /// in the order in which it makes them.
    fn applications_of_fields(&self, type_code: i16, handle: Handle) -> Vec<u64> {
        const ANNOTATIVE: &str = "AcadAnnotative";
        const ACAD: &str = "ACAD";
        let says = |application: &str, is_said: fn(&[crate::xdata::XDataValue]) -> bool| {
            self.existing_xdata_records(handle, application).iter().any(|values| is_said(values))
        };
        let has_mark = |is_annotative: bool| {
            is_annotative || says(ANNOTATIVE, |values| library_eed::annotative_in(values).is_some())
        };
        let mut names: Vec<&str> = Vec::new();
        match (type_code, self.document.objects.get(&handle)) {
            (_, Some(crate::objects::ObjectType::Field(field))) => {
                names.extend(field.xdata.records().iter().map(|record| record.application_name.as_str()));
            }
            (_, Some(crate::objects::ObjectType::UnderlayDefinition(definition))) if definition.unloaded => {
                names.push(ACAD);
            }
            (OBJ_STYLE, _) => {
                if let Some(style) = self.document.text_styles.iter().find(|style| style.handle == handle) {
                    names.extend(has_mark(style.annotative).then_some(ANNOTATIVE));
                    names.extend((!style.true_type_font.trim().is_empty()).then_some(ACAD));
                }
            }
            (OBJ_DIMSTYLE, _) => {
                if let Some(style) = self.document.dim_styles.iter().find(|style| style.handle == handle) {
                    names.extend(has_mark(style.annotative).then_some(ANNOTATIVE));
                }
            }
            (OBJ_BLOCK_HEADER, _) if !self.version.r2007_plus() => {
                use crate::tables::block_record::design_center_units;
                let mut records = self.document.block_records.iter();
                let has_units = records.any(|record| record.handle == handle && record.units != 0)
                    || says(ACAD, |values| design_center_units(values).is_some());
                names.extend(has_units.then_some(ACAD));
            }
            _ => {}
        }
        names
            .into_iter()
            .filter_map(|name| self.document.app_ids.get(name).map(|app| app.handle.value()))
            .collect()
    }

    /// Whether an application has a block on an object as read from a file.
    pub(super) fn has_stored_eed(&self, handle: Handle, application: &str) -> bool {
        let apps = standing_eed::registrations(self.document, application);
        let mut blocks = self.document.eed_by_handle.get(&handle).into_iter().flatten();
        blocks.any(|(owner, _)| apps.contains(owner))
    }

    /// The values of each record or, without one, of each block that an
    /// application has on an object.
    pub(super) fn existing_xdata_records(
        &self,
        handle: Handle,
        application: &str,
    ) -> Vec<Cow<'_, [crate::xdata::XDataValue]>> {
        if let Some(data) = self.document.object_xdata.get(&handle) {
            if data.get_record(application).is_some() || data.taken_out(application).next().is_some() {
                let records = data.records();
                let own: Vec<usize> = data.indices_of(application).collect();
                return own
                    .into_iter()
                    .map(|index| Cow::Borrowed(records[index].values.as_slice()))
                    .collect();
            }
        }
        let Some(app) = self.document.app_ids.get(application) else {
            return Vec::new();
        };
        self.document
            .eed_by_handle
            .get(&handle)
            .into_iter()
            .flatten()
            .filter(|(owner, _)| *owner == app.handle.value())
            .filter_map(|(_, bytes)| self.decoded_eed(bytes))
            .map(Cow::Owned)
            .collect()
    }

    /// Whether this save writes the stored blocks of extended data by their
    /// bytes. Its texts are Unicode from AC1021 on and have a code page before.
    fn copies_eed(&self) -> bool {
        self.document.dwg_source_version.is_none_or(|source| {
            (source >= crate::types::DxfVersion::AC1021)
                == (self.dxf_version >= crate::types::DxfVersion::AC1021)
        })
    }

    /// As [`Self::existing_xdata_records`], and where a caller took the record
    /// of an only block out of the decoded data, the values of that block: it
    /// is still written ([`standing_eed::stand`]), so a field that it stands
    /// for has to be held against it. In a save that cannot write the stored
    /// blocks they stand for nothing.
    pub(super) fn standing_xdata_records(
        &self,
        handle: Handle,
        application: &str,
    ) -> Vec<Cow<'_, [crate::xdata::XDataValue]>> {
        let data = self.document.object_xdata.get(&handle);
        let is_decoded = data.is_some_and(|data| data.get_record(application).is_some());
        if !is_decoded && !self.copies_eed() {
            return Vec::new();
        }
        let records = self.existing_xdata_records(handle, application);
        if !records.is_empty() {
            return records;
        }
        let apps = standing_eed::registrations(self.document, application);
        let blocks = self.document.eed_by_handle.get(&handle).into_iter().flatten();
        let own = blocks.filter(|(app, _)| apps.contains(app));
        let read: Vec<_> = own.filter_map(|(_, bytes)| self.decoded_eed(bytes)).map(Cow::Owned).collect();
        if read.len() == 1 { read } else { records }
    }

    pub(super) fn existing_xdata_values(
        &self,
        handle: Handle,
        application: &str,
    ) -> Option<Vec<crate::xdata::XDataValue>> {
        if let Some(record) = self
            .document
            .object_xdata
            .get(&handle)
            .and_then(|data| data.get_record(application))
        {
            return Some(record.values.clone());
        }
        self.decoded_raw_eed(self.document.eed_by_handle.get(&handle)?, application)
    }

    /// The values of an application in extended data kept as the bytes read.
    fn decoded_raw_eed(
        &self,
        blocks: &[(u64, Vec<u8>)],
        application: &str,
    ) -> Option<Vec<crate::xdata::XDataValue>> {
        let app = self.document.app_ids.get(application)?;
        let (_, raw) = blocks
            .iter()
            .find(|(app_handle, _)| *app_handle == app.handle.value())?;
        let source_version = self.document.dwg_source_version.unwrap_or(self.dxf_version);
        crate::io::dwg::eed_codec::decode_values(
            raw,
            source_version >= crate::types::DxfVersion::AC1021,
            |handle| {
                self.document
                    .layers
                    .iter()
                    .find(|layer| layer.handle.value() == handle)
                    .map(|layer| layer.name.clone())
            },
        )
    }

    /// As [`write_common_non_entity_data`], but merges one extra EED block
    /// (e.g. the annotative marker) with any raw EED preserved by handle.
    /// Modeled values replace their source group, preserving other values in
    /// the same application payload.
    pub fn write_common_non_entity_data_eed(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        extra_eed: Vec<(u64, Vec<u8>)>,
    ) {
        self.write_common_non_entity_data_eed_internal(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            extra_eed,
            false,
            false,
            None,
            false,
            None,
            &[],
        );
    }

    /// As [`Self::write_common_non_entity_data_eed`], but the owner
    /// reference is written in `owner_form`, the form the record's own
    /// bytes used (see [`HandleRefForm`]); `None` keeps the crate's
    /// present choice, the absolute soft pointer. The civil rewrite keeps
    /// the records it touches on their captured owner chunks.
    #[cfg(feature = "civil")]
    #[expect(clippy::too_many_arguments, reason = "one argument per field of the common object data it writes")]
    pub(super) fn write_common_non_entity_data_owner_formed(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        extra_eed: Vec<(u64, Vec<u8>)>,
        owner_form: Option<HandleRefForm>,
    ) {
        self.write_common_non_entity_data_eed_internal(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            extra_eed,
            false,
            false,
            None,
            false,
            owner_form,
            &[],
        );
    }

    /// As [`write_common_non_entity_data_eed`], but each extra EED block is
    /// the whole record of its application: it replaces the source record
    /// instead of being merged into it.
    pub(super) fn write_common_non_entity_data_replacing_eed(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        extra_eed: Vec<(u64, Vec<u8>)>,
    ) {
        self.write_common_non_entity_data_eed_internal(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            extra_eed,
            false,
            false,
            None,
            true,
            None,
            &[],
        );
    }

    /// As [`write_common_non_entity_data_eed`], but `stored_eed` is written as
    /// given: these blocks are the whole data of their applications, in order.
    /// An empty one holds the place of a block of the source that is left out.
    #[expect(clippy::too_many_arguments, reason = "the common fields of an object as its caller gives them, and beside them its stored extended data")]
    pub(super) fn write_common_non_entity_data_stored_eed(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        extra_eed: Vec<(u64, Vec<u8>)>,
        stored_eed: &[(u64, Vec<u8>)],
    ) {
        self.write_common_non_entity_data_eed_internal(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            extra_eed,
            false,
            false,
            None,
            false,
            None,
            stored_eed,
        );
    }

    pub(super) fn write_common_non_entity_data_relative_owner(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
    ) {
        self.write_common_non_entity_data_eed_internal(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            Vec::new(),
            true,
            false,
            None,
            false,
            None,
            &[],
        );
    }

    /// Write common fields that are fully represented by the typed object.
    /// `owner_form` is the reference form the record's own bytes used for the
    /// owner (see [`HandleRefForm`]); `None` keeps the crate's present
    /// choice, the absolute soft pointer.
    #[expect(clippy::too_many_arguments, reason = "one argument per field of the common object data it writes")]
    pub(super) fn write_complete_non_entity_data(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        extra_eed: Vec<(u64, Vec<u8>)>,
        has_ds_data: bool,
        owner_form: Option<HandleRefForm>,
    ) {
        self.write_common_non_entity_data_eed_internal(
            type_code,
            handle,
            owner_handle,
            reactors,
            xdictionary_handle,
            extra_eed,
            false,
            true,
            Some(has_ds_data),
            false,
            owner_form,
            &[],
        );
    }

    #[expect(clippy::too_many_arguments, reason = "the shared body of the common object data writers, which pass their fields and options through")]
    fn write_common_non_entity_data_eed_internal(
        &mut self,
        type_code: i16,
        handle: Handle,
        owner_handle: Handle,
        reactors: &[Handle],
        xdictionary_handle: &Option<Handle>,
        extra_eed: Vec<(u64, Vec<u8>)>,
        relative_owner: bool,
        complete_common: bool,
        has_ds_data_override: Option<bool>,
        replace_extra: bool,
        owner_form: Option<HandleRefForm>,
        stored_eed: &[(u64, Vec<u8>)],
    ) {
        // ── writeCommonData portion ──

        self.pending_type_code = Some(type_code);
        // Object type
        self.writer.write_object_type(type_code);

        // R2000..R2007: size placeholder (AC1015..AC1021)
        // C#: this._version >= AC1015 && this._version < AC1024
        // R2010 (AC1024) does NOT get a size placeholder.
        if self.version.r2000_plus() && !self.version.r2010_plus() {
            self.writer.save_position_for_size();
        }

        // Handle (absolute)
        self.writer
            .main_mut()
            .write_handle_undefined(handle.value());

        // Capture this object's source lists before replacing any blocks.
        // Only a file-derived raw entry establishes source order, even when
        // its blocks have all been moved or edited since reading.
        let raw = self.document.eed_by_handle.get(&handle);
        let held = self
            .document
            .object_xdata(handle)
            .map_or(&[][..], |data| data.records());
        let object = self.document.objects.get(&handle);
        // A FIELD keeps the data it was read with itself.
        let own = match object {
            Some(crate::objects::ObjectType::Field(field)) => field.xdata.records(),
            _ => &[],
        };
        let source = raw
            .filter(|_| self.document.has_read_eed(handle))
            .map(|raw| ObjectEedSource {
                raw,
                decoded: if own.is_empty() { held } else { own },
            });

        // A collection says as well which records were taken out of it.
        let mut eed = match object {
            Some(crate::objects::ObjectType::Field(field)) => {
                let mut eed = field.xdata.clone();
                for record in held {
                    eed.add_record(record.clone());
                }
                eed
            }
            _ => self.document.object_xdata(handle).cloned().unwrap_or_default(),
        };
        eed.raw_dwg_eed = raw.cloned().unwrap_or_default();
        eed.raw_dwg_eed
            .retain(|(app, _)| !stored_eed.iter().any(|(stored, _)| stored == app));
        // The data a caller took out of a FIELD takes its blocks along, also
        // where another collection was put in its place.
        let unclaimed_goes =
            source.is_some() && matches!(object, Some(crate::objects::ObjectType::Field(_)));
        let of_acad = match object {
            Some(crate::objects::ObjectType::UnderlayDefinition(_)) => standing_eed::registrations(self.document, "ACAD"),
            _ => Vec::new(),
        };
        // The mark a caller took off by loading the file again.
        if matches!(object, Some(crate::objects::ObjectType::UnderlayDefinition(def)) if !def.unloaded) {
            eed.raw_dwg_eed.retain(|(app, bytes)| {
                !of_acad.contains(app)
                    || !self
                        .decoded_eed(bytes)
                        .is_some_and(|values| crate::xdata::is_unloaded_mark(&values))
            });
        }
        let mut merged = 0;
        // Applications whose modeled values stand among the blocks read.
        let mut modeled = Vec::new();
        let mut opaque_extra = Vec::new();
        for (app_handle, bytes) in extra_eed {
            let application = self
                .document
                .app_ids
                .iter()
                .find(|app| app.handle.value() == app_handle);
            let values = crate::io::dwg::eed_codec::decode_values(
                &bytes,
                self.version.r2007_plus(),
                |handle| {
                    self.document
                        .layers
                        .iter()
                        .find(|layer| layer.handle.value() == handle)
                        .map(|layer| layer.name.clone())
                },
            );
            let has_blocks = eed.raw_dwg_eed.iter().any(|(app, _)| *app == app_handle);
            if let (Some(application), Some(values)) = (application, values) {
                let mut replacement = crate::xdata::ExtendedDataRecord::new(&application.name);
                replacement.values = values;
                // The mark is a block of its own, never a value of another one
                // that was read. Each that was read goes out as it was.
                if eed.raw_dwg_eed.iter().any(|(app, _)| of_acad.contains(app))
                    && matches!(object, Some(crate::objects::ObjectType::UnderlayDefinition(_)))
                    && crate::xdata::is_unloaded_mark(&replacement.values)
                {
                    let marks: Vec<_> = eed
                        .raw_dwg_eed
                        .iter()
                        .filter(|(app, _)| of_acad.contains(app))
                        .filter_map(|(_, bytes)| self.decoded_eed(bytes))
                        .enumerate()
                        .filter(|(_, values)| crate::xdata::is_unloaded_mark(values))
                        .collect();
                    if marks.is_empty() {
                        eed.add_record(replacement);
                    }
                    for (place, values) in marks {
                        let mut mark = crate::xdata::ExtendedDataRecord::new(&application.name);
                        mark.values = values;
                        eed.insert_record_of_application(mark, place);
                    }
                    modeled.push(app_handle);
                    continue;
                }
                if source.is_some() && has_blocks {
                    // The other blocks of the application stay, each in its
                    // place, and those that do not decode.
                    if eed.get_record(&application.name).is_none()
                        && eed.taken_out(&application.name).next().is_none()
                    {
                        let values: Vec<_> = eed
                            .raw_dwg_eed
                            .iter()
                            .filter(|(app, _)| *app == app_handle)
                            .filter_map(|(_, bytes)| self.decoded_eed(bytes))
                            .collect();
                        for values in values {
                            let mut record = crate::xdata::ExtendedDataRecord::new(&application.name);
                            record.values = values;
                            eed.add_record(record);
                        }
                    }
                    if replace_extra {
                        eed.replace_in_place(replacement);
                    } else {
                        let written = replacement.values.clone();
                        eed.merge_modeled_in_place(replacement, |values| {
                            library_eed::holds(&written, values)
                        });
                    }
                    modeled.push(app_handle);
                    continue;
                }
                if replace_extra {
                    // The block is the application's whole record.
                    eed.remove_record(&application.name);
                } else if eed.get_record(&application.name).is_none() {
                    if let Some(values) = self.existing_xdata_values(handle, &application.name) {
                        let mut source = crate::xdata::ExtendedDataRecord::new(&application.name);
                        source.values = values;
                        eed.add_record(source);
                    }
                }
                eed.merge_modeled_record(&replacement);
                merged += 1;
                eed.raw_dwg_eed.retain(|(app, _)| *app != app_handle);
            } else {
                eed.raw_dwg_eed.retain(|(app, _)| *app != app_handle);
                opaque_extra.push((app_handle, bytes));
            }
        }
        let unclaimed =
            Unclaimed { beside_opaque: Some(&modeled), goes: unclaimed_goes, is_apart: false };
        let order = match source {
            Some(source) => EedOrder::Read(source),
            None if eed.len() + eed.raw_dwg_eed.len() > 1 => {
                EedOrder::New(self.applications_of_fields(type_code, handle))
            }
            None => EedOrder::New(Vec::new()),
        };
        self.write_extended_data_in_order(&eed, &opaque_extra, order, stored_eed, merged, unclaimed);

        // ── R13-R14 Only: size placeholder (after xdata, before owner) ──
        if self.version.r13_14_only() {
            self.writer.save_position_for_size();
        }

        // ── HANDLE: Owner handle (soft pointer) ──
        // Check for owner override (e.g. for ATTRIB extension dictionaries
        // whose parent entity was re-allocated with a new handle)
        let effective_owner = self
            .owner_overrides
            .get(&handle)
            .copied()
            .unwrap_or(owner_handle);
        if relative_owner && !effective_owner.is_null() {
            self.writer
                .write_handle_relative(handle.value(), effective_owner.value());
        } else if let Some(form) = owner_form.filter(|_| !effective_owner.is_null()) {
            // The form the record's own bytes used for the owner: the same
            // code, the offset recomputed from the current pair (an
            // unchanged record re-encodes byte for byte; a remapped record
            // handle keeps the owner pointing at the same target).
            self.writer.write_handle_with_form(
                DwgReferenceType::SoftPointer,
                handle.value(),
                effective_owner.value(),
                form,
            );
        } else {
            self.writer
                .write_handle(DwgReferenceType::SoftPointer, effective_owner.value());
        }

        // ── writeReactorsAndDictionaryHandle portion ──

        // Use side-channel reactors if struct reactors are empty (roundtrip preservation)
        let effective_reactors: Vec<Handle>;
        let reactors_to_write: &[Handle] = if reactors.is_empty() && !complete_common && !self.document.is_emptied(handle) {
            if let Some(saved) = self.document.reactors_by_handle.get(&handle) {
                effective_reactors = saved.clone();
                &effective_reactors
            } else {
                reactors
            }
        } else {
            reactors
        };

        // Only the original orphan case, never a deleted or newly added link.
        // Where the read noted which reactors named nothing, the note decides.
        let list = (handle, super::DwgList::ObjectReactors);
        let source_orphan = !self.document.dwg_read_notes.missing.contains_key(&list)
            && reactors_to_write == [owner_handle]
            && !owner_handle.is_null()
            && matches!(
                (
                    self.document.source_orphan_xrecords.get(&handle),
                    self.document.objects.get(&handle),
                ),
                (Some(orig), Some(crate::objects::ObjectType::XRecord(cur)))
                    if orig.owner == owner_handle
                        && orig.reactors == reactors_to_write
                        && orig.raw_dwg_version == Some(self.dxf_version)
                        && {
                            let mut current = cur.clone();
                            if current.entries_complete && current.raw_data.is_empty() {
                                current.raw_dwg_data = None;
                                current.raw_dwg_handle_bits = 0;
                            }
                            orig == &current
                        }
            );
        let reactors_to_write = if source_orphan {
            reactors_to_write.to_vec()
        } else {
            // Dangling reactors dropped (see `live_handles`)
            self.written_members(handle, super::DwgList::ObjectReactors, reactors_to_write)
        };
        // MAIN: Reactor count
        self.writer.write_bit_long(reactors_to_write.len() as i32);

        // HANDLE: Reactor handles
        for r in &reactors_to_write {
            self.writer
                .write_handle(DwgReferenceType::SoftPointer, r.value());
        }

        // Use side-channel xdictionary if struct value is None (roundtrip preservation)
        // Only use it if the xdictionary object actually exists in document.objects,
        // otherwise strict readers report an erased object for the dangling reference.
        let effective_xdic = if xdictionary_handle.is_none() && !complete_common {
            self.extension_dictionary_handle(handle)
                .filter(|xdic| self.document.objects.contains_key(xdic))
        } else {
            *xdictionary_handle
        };

        // R2004+: MAIN no-xdic flag + conditional HANDLE xdic
        // Pre-R2004: HANDLE xdic always written (0 if null)
        let no_xdic = effective_xdic.is_none();
        if self.version.r2004_plus() {
            self.writer.write_bit(no_xdic);
            if !no_xdic {
                self.writer.write_handle(
                    DwgReferenceType::HardOwnership,
                    effective_xdic.unwrap().value(),
                );
            }
        } else {
            // Pre-R2004: always emit xdic handle (0 if None)
            let xdic_val = effective_xdic.map(|h| h.value()).unwrap_or(0);
            self.writer
                .write_handle(DwgReferenceType::HardOwnership, xdic_val);
        }

        // Enqueue extension dictionary so its object is written later
        if let Some(xdic) = effective_xdic {
            if !xdic.is_null() {
                self.object_queue.push_back(xdic);
            }
        }

        // R2013+: retain data-store links while reusing the source section.
        if self.version.r2013_plus(self.dxf_version) {
            let has_ds_data = has_ds_data_override.unwrap_or_else(|| self.has_kept_store_data(handle));
            self.writer.write_bit(has_ds_data);
        }
    }

    /// Whether the record read under `handle` has data in a data store that this save keeps.
    pub(super) fn has_kept_store_data(&self, handle: Handle) -> bool {
        self.document.dwg_source_version == Some(self.dxf_version)
            && self.document.dwg_data_store_handles.contains(&handle)
    }

    // ── write_xref_dependant_bit ────────────────────────────────────
    /// 64-group "xref dependant" flag.
    pub fn write_xref_dependant_bit(&mut self) {
        self.write_xref_dependant_bit_value(false);
    }

    /// 64-group "xref dependant" flag with explicit value.
    pub fn write_xref_dependant_bit_value(&mut self, xref_dep: bool) {
        self.write_xref_table_flags(false, false, xref_dep);
    }

    pub fn write_xref_table_flags(
        &mut self,
        xref_reference: bool,
        xref_resolved: bool,
        xref_dependent: bool,
    ) {
        if self.version.r2007_plus() {
            // R2007+: is_xref_resolved BS — only 0 (not xref-dependent) or
            // 256 (0x100, xref-resolved) are valid; the reader derives
            // is_xref_dep from `== 256`. Writing 0x10 makes ACAD reject the
            // record (eDwgObjectImproperlyRead) on xref-dependent table entries.
            let combined: i16 = if xref_resolved || xref_dependent {
                0x100
            } else {
                0
            };
            self.writer.write_bit_short(combined);
        } else {
            // Pre-R2007: 64-flag B (Referenced), xrefindex+1 BS, Xdep B (XrefDependent)
            self.writer.write_bit(xref_reference);
            self.writer
                .write_bit_short(if xref_resolved { 0x100 } else { 0 });
            self.writer.write_bit(xref_dependent);
        }
    }

    // ── write_extended_data ─────────────────────────────────────────
    /// Write registered-application extended data (XDATA) blocks.
    ///
    /// `xdata.raw_dwg_eed` blocks (captured verbatim on a DWG read) are written
    /// back byte-for-byte to preserve round-trip fidelity. Structured
    /// `xdata.records()` — e.g. XDATA a plugin attaches via `write_record` —
    /// are encoded into EED bytes and appended for any application not already
    /// carried verbatim, so they survive a save instead of being dropped.
    /// When neither is present a lone BS 0 terminator is written (no EED).
    pub fn encode_xdata_record(
        &self,
        rec: &crate::xdata::ExtendedDataRecord,
    ) -> Option<(u64, Vec<u8>)> {
        let app = self.document.app_ids.get(&rec.application_name)?;
        let bytes = self.encode_xdata_values(&rec.application_name, &rec.values)?;
        Some((app.handle.value(), bytes))
    }

    /// The bytes of a block that is put together anew. What has no room in it
    /// is told to [`Self::cut_eed`]: a text behind one byte that holds its
    /// length, or the whole, which is then `None`.
    fn encode_xdata_values(&self, application: &str, values: &[crate::xdata::XDataValue]) -> Option<Vec<u8>> {
        if let Some(bytes) = self.text_too_long(values) {
            self.cut_eed(application, EedCut::Text(bytes));
        }
        let code_page =
            crate::io::dxf::code_page::dwg_code_page_index(&self.document.header.code_page);
        // The declared DWG page decides the bytes, including its fallback for
        // pages without a decoder here.
        let encoding = crate::io::dxf::code_page::encoding_from_dwg_code_page(code_page);
        let bytes = crate::io::dwg::eed_codec::encode_values_with_encoding(
            self.version.r2007_plus(),
            values,
            encoding,
            code_page,
            |name| {
                self.document
                    .layers
                    .get(name)
                    .map(|l| l.handle)
                    .or_else(|| self.document.layer_read_as(name))
                    .map_or(0, |handle| handle.value())
            },
        );
        if bytes.len() > i16::MAX as usize {
            self.cut_eed(application, EedCut::Whole(bytes.len()));
            return None;
        }
        Some(bytes)
    }

    pub fn write_extended_data(&mut self, xdata: &crate::xdata::ExtendedData) {
        self.write_extended_data_with(xdata, &[]);
    }

    pub fn write_extended_data_with(
        &mut self,
        xdata: &crate::xdata::ExtendedData,
        extra: &[(u64, Vec<u8>)],
    ) {
        // Nothing refuses a caller's data on an entity, so it is written also
        // beside a block that does not decode.
        let is_apart = self.document.dwg_source_version.is_some() && !xdata.is_decoded();
        let unclaimed = Unclaimed { beside_opaque: None, goes: false, is_apart };
        let order = if xdata.is_copied() { EedOrder::New(Vec::new()) } else { EedOrder::InPlace };
        self.write_extended_data_in_order(xdata, extra, order, &[], 0, unclaimed);
    }

    /// The values of a stored block of extended data, in the text form of the
    /// format it was read from.
    fn decoded_eed(&self, bytes: &[u8]) -> Option<Vec<crate::xdata::XDataValue>> {
        let source_version = self.document.dwg_source_version.unwrap_or(self.dxf_version);
        standing_eed::decode(self.document, source_version >= crate::types::DxfVersion::AC1021, bytes)
    }

    /// `stored` blocks are the whole data of their applications and are written
    /// as given, before the last `merged` records of `xdata`.
    fn write_extended_data_in_order(
        &mut self,
        xdata: &crate::xdata::ExtendedData,
        extra: &[(u64, Vec<u8>)],
        order: EedOrder<'_>,
        stored: &[(u64, Vec<u8>)],
        merged: usize,
        unclaimed: Unclaimed<'_>,
    ) {
        // EED string entries (code 0) are code-page encoded pre-R2007 and
        // UTF-16 in R2007+, so verbatim `raw_dwg_eed` bytes captured from a
        // different encoding family garble and desync the record. Drop them on
        // an incompatible cross-version save (write no EED) rather than corrupt.
        let eed_compatible = self.copies_eed();

        // Verbatim blobs captured on read. Dropped on a cross-version save whose
        // string encoding family differs (they'd garble); freshly-encoded
        // records below are always emitted in the target version's encoding.
        // A block names its application by APPID handle. One carried over
        // from another drawing names a handle that is no APPID here, and the
        // reference program rejects the whole file (eInvalidInput); it is
        // dropped instead.
        let registered = |app: u64| {
            self.document
                .app_ids
                .iter()
                .any(|a| a.handle.value() == app)
        };
        let read: Vec<(u64, &[u8])> = if eed_compatible {
            xdata
                .raw_dwg_eed
                .iter()
                // Size 0 is the EED terminator, not a block (#597).
                .filter(|(app, bytes)| !bytes.is_empty() && registered(*app))
                .map(|(app, bytes)| (*app, bytes.as_slice()))
                .collect()
        } else {
            Vec::new()
        };
        // A blob whose decoded record has been edited since (an XDATA point
        // moved with its entity, a plugin rewrite) gives its place to the
        // record.
        let standing =
            standing_eed::stand(self.document, self.version.r2007_plus(), xdata, &read, unclaimed);
        let encoded = |record: usize| {
            let record = &xdata.records()[record];
            self.encode_xdata_values(&record.application_name, &record.values)
                .filter(|bytes| !bytes.is_empty())
                .map(Cow::Owned)
        };
        let read_places = match &order {
            EedOrder::Read(source) => source.places_of(&read),
            _ => Vec::new(),
        };
        let mut places = Vec::new();
        // For a new object, what each block is and which among its like.
        let is_new = matches!(order, EedOrder::New(_));
        let mut ranks = Vec::new();
        // Under whichever registrations of the application they stand.
        let has_several = |app: u64| {
            let entry = self.document.app_ids.iter().find(|entry| entry.handle.value() == app);
            let own = entry.map(|entry| standing_eed::registrations(self.document, &entry.name));
            own.is_some_and(|own| read.iter().filter(|(owner, _)| own.contains(owner)).count() > 1)
        };
        let mut blocks: Vec<(u64, Cow<'_, [u8]>)> = Vec::with_capacity(read.len());
        for (index, (app, bytes)) in read.iter().enumerate() {
            let bytes = match standing.blocks[index] {
                Standing::AsRead => Some(Cow::Borrowed(*bytes)),
                Standing::Record(record) => encoded(record),
                Standing::Gone => None,
            };
            if let Some(bytes) = bytes {
                blocks.push((*app, bytes));
                places.push(read_places.get(index).copied().flatten());
                if is_new {
                    ranks.push(match standing.blocks[index] {
                        Standing::Record(record) if !has_several(*app) => (1, record),
                        _ => (0, index),
                    });
                }
            }
        }
        let placed_count = blocks.len();

        // Only registered applications can be encoded. An explicit extra block
        // for the same application takes precedence, and stored ones under
        // whichever of its registrations.
        let stored_names: Vec<&str> = self
            .document
            .app_ids
            .iter()
            .filter(|entry| stored.iter().any(|(app, _)| *app == entry.handle.value()))
            .map(|entry| entry.name.as_str())
            .collect();
        let is_stored =
            |name: &str| stored_names.iter().any(|stored| crate::xdata::same_application(stored, name));
        let mut stored_at = None;
        for (index, record) in xdata.records().iter().enumerate() {
            if !stored.is_empty() && index + merged == xdata.len() {
                stored_at = Some(blocks.len());
            }
            let Some(app) = self.document.app_ids.get(&record.application_name) else {
                // Left out in any case, but no block without room goes unsaid.
                self.encode_xdata_values(&record.application_name, &record.values);
                continue;
            };
            let app = app.handle.value();
            if standing.placed[index]
                || is_stored(&record.application_name)
                || extra.iter().any(|(a, _)| *a == app)
            {
                continue;
            }
            if let Some(bytes) = self
                .encode_xdata_values(&record.application_name, &record.values)
                .filter(|bytes| !bytes.is_empty())
            {
                blocks.push((app, Cow::Owned(bytes)));
                if is_new {
                    ranks.push(if index + merged < xdata.len() { (1, index) } else { (3, index) });
                }
            }
        }
        let stored_at = stored_at.unwrap_or(blocks.len());
        if is_new {
            ranks.splice(stored_at..stored_at, (0..stored.len()).map(|index| (2, index)));
        }
        blocks.splice(
            stored_at..stored_at,
            stored
                .iter()
                .map(|(app, bytes)| (*app, Cow::Borrowed(bytes.as_slice()))),
        );
        blocks.extend(
            extra
                .iter()
                .filter(|(_, bytes)| !bytes.is_empty())
                .map(|(app, bytes)| (*app, Cow::Borrowed(bytes.as_slice()))),
        );

        match order {
            EedOrder::Read(source) if blocks.len() > 1 && blocks.len() > placed_count => {
                places.resize(blocks.len(), None);
                let is_known = |app| read.iter().any(|(owner, _)| *owner == app);
                source.restore_order(self.document, &mut blocks, &mut places, is_known);
            }
            EedOrder::New(of_fields) if blocks.len() > 1 => {
                ranks.resize(blocks.len(), (4, 0));
                for ((app, _), rank) in blocks.iter().zip(&mut ranks) {
                    let place = of_fields.iter().position(|owner| owner == app);
                    if let Some(place) = place.filter(|_| !has_several(*app)) {
                        *rank = (3, place);
                    }
                }
                let mut ranked: Vec<_> = ranks.into_iter().zip(blocks).collect();
                ranked.sort_by_key(|(rank, _)| *rank);
                blocks = ranked.into_iter().map(|(_, block)| block).collect();
            }
            _ => {}
        }
        if let Some(kept) = &mut self.kept_xdata {
            kept.extend(blocks.iter().map(|(app, bytes)| (*app, bytes.to_vec())));
        }
        // A block that comes put together for a value of the record's own.
        if let Some((app, bytes)) = blocks.iter().find(|(_, bytes)| bytes.len() > i16::MAX as usize) {
            let name = self.document.app_ids.iter().find(|entry| entry.handle.value() == *app);
            self.cut_eed(name.map_or("", |entry| entry.name.as_str()), EedCut::Whole(bytes.len()));
        }
        for (app_handle, raw_bytes) in &blocks {
            // An empty stored block only held a place in the order.
            if raw_bytes.is_empty() {
                continue;
            }
            // BS size of this application's data block
            self.writer.write_bit_short(raw_bytes.len() as i16);
            // Application handle — always in main stream (HardPointer reference type)
            self.writer.main_mut().write_handle(
                DwgReferenceType::HardPointer,
                *app_handle,
            );
            // Raw xdata bytes — to main stream byte-for-byte
            for &b in raw_bytes.iter() {
                self.writer.write_byte(b);
            }
        }
        // Final BS 0 terminator
        self.writer.write_bit_short(0);
    }

    // ── sub-entity handle allocator ────────────────────────────────
    /// Allocate a new unique handle for sub-entities (vertices, seqend)
    /// that don't have handles assigned by the document.
    pub fn alloc_handle(&mut self) -> Handle {
        let h = self.document.dwg_read_notes.free_handle(self.next_alloc_handle).unwrap_or(u64::MAX);
        self.next_alloc_handle = h + 1;
        Handle::new(h)
    }

    // ── class_type_code ─────────────────────────────────────────────
    /// Look up the DXF class number for an UNLISTED object type.
    ///
    /// In the reference implementation, types not in the `ObjectType` enum (UNLISTED)
    /// **always** use their DXF class number (500+) as the DWG type
    /// code — regardless of version.  Only fixed types (0–82 in the
    /// ODA spec) use literal type codes.
    /// The class a binary proxy stands for, when that is a toolset class or
    /// one another application registered, and the proxy's streams were filed
    /// by the version being written: the record is then written under that
    /// class number, as its application stored it, so that the application
    /// finds its own record again. `None` otherwise, and the record stays a
    /// proxy.
    pub fn revived_proxy_class(&self, class_id: i32, dwg_version: i32, entity: bool) -> Option<i16> {
        let class = self
            .document
            .classes
            .iter()
            .find(|class| i32::from(class.class_number) == class_id)?;
        let toolset = crate::classes::toolset::toolset_of(&class.dxf_name, &class.cpp_class_name, &class.application_name);
        if toolset.is_none() && !(class.is_from_application() && class.is_an_entity == entity) {
            return None;
        }
        let filed = i32::from(crate::io::dwg::dwg_stream_writers::aux_header_writer::dwg_internal_version(self.dxf_version));
        (class_id >= 500 && dwg_version == filed).then_some(class.class_number)
    }

    pub fn class_type_code(&self, dxf_name: &str, fallback: i16) -> i16 {
        self.document
            .classes
            .get_by_name(dxf_name)
            .map(|c| c.class_number)
            .unwrap_or(fallback)
    }

    /// Type code for a record read from a source file: keeps `source` while
    /// it still names a class called `dxf_name`. Two classes may share a DXF
    /// name (AEC drawings carry two `AEC_LIST_DEF` entries), so the lookup
    /// by name would move the objects of one of them to the other class.
    pub fn source_class_type_code(&self, dxf_name: &str, source: i16) -> i16 {
        let kept = self
            .document
            .classes
            .iter()
            .any(|c| c.class_number == source && c.dxf_name.eq_ignore_ascii_case(dxf_name));
        if kept {
            source
        } else {
            self.class_type_code(dxf_name, source)
        }
    }

    /// Type code of a toolset record that stores `source`: that of its class
    /// by both names, else as [`Self::source_class_type_code`] finds it.
    pub(super) fn toolset_type_code(&self, dxf_name: &str, cpp_class_name: &str, source: i16) -> i16 {
        let number = |class: &crate::classes::DxfClass| class.class_number;
        let is_exact = |class: &crate::classes::DxfClass| {
            class.dxf_name.eq_ignore_ascii_case(dxf_name) && class.cpp_class_name == cpp_class_name
        };
        let classes = &self.document.classes;
        if classes.iter().any(|class| class.class_number == source && is_exact(class)) {
            return source;
        }
        classes
            .get_exact(dxf_name, cpp_class_name)
            .map_or_else(|| self.source_class_type_code(dxf_name, source), number)
    }

    // ── entity-mode helper ──────────────────────────────────────────
    /// Returns the 2-bit entity-mode value (per ODA spec §19.4.4):
    /// - 0 = owned (owner handle present) — VERTEX, ATTRIB, SEQEND,
    ///   or entity inside a named block
    /// - 1 = paper-space entity (BB 01 -> the active paper-space block)
    /// - 2 = model-space entity (BB 10 → *Model_Space)
    ///
    /// Other paper-space layouts retain an explicit owner handle.
    fn get_entity_mode(&self, owner_handle: &Handle) -> u8 {
        self.entity_modes.get(owner_handle).copied().unwrap_or(0)
    }

    /// The entity mode of each block record's entities, by the record's
    /// handle, built once per writer: searching the block records for every
    /// entity made writing a drawing with many blocks quadratic. The first
    /// record with a handle decides, as a search of the table in order would.
    pub(super) fn build_entity_modes(
        document: &crate::document::CadDocument,
        paper_space_block_handle: Handle,
    ) -> std::collections::HashMap<Handle, u8> {
        let mut modes = std::collections::HashMap::with_capacity(document.block_records.len());
        for br in document.block_records.iter() {
            let mode = if br.name.eq_ignore_ascii_case("*MODEL_SPACE") {
                2 // model space (BB 10)
            } else if br.handle == paper_space_block_handle {
                // Paper-space mode names the active layout's *Paper_Space;
                // the other layouts' *Paper_SpaceN records, like named
                // blocks, store their owner.
                1 // paper space (BB 01)
            } else {
                0 // owner handle follows
            };
            modes.entry(br.handle).or_insert(mode);
        }
        modes
    }
}

// ── Helper: write modular-short to a byte vec ───────────────────────
/// Encode `value` as a DWG modular short (MS) and append to `output`.
/// Each 16-bit word carries 15 data bits; bit 15 = continuation flag.
pub(crate) fn write_modular_short_bytes(output: &mut Vec<u8>, value: usize) {
    let mut remaining = value;
    loop {
        let word = (remaining & 0x7FFF) as u16;
        remaining >>= 15;
        if remaining > 0 {
            output.extend_from_slice(&(word | 0x8000).to_le_bytes());
        } else {
            output.extend_from_slice(&word.to_le_bytes());
            break;
        }
    }
}

/// Encode `value` as a DWG modular char (MC) and append to `output`.
/// Each byte carries 7 data bits; bit 7 = continuation flag.
/// This is used for R2010+ handle-stream bit count in the record header.
pub(crate) fn write_modular_char_bytes(output: &mut Vec<u8>, value: usize) {
    if value == 0 {
        output.push(0);
        return;
    }
    let mut remaining = value;
    while remaining > 0 {
        let b = (remaining & 0x7F) as u8;
        remaining >>= 7;
        if remaining > 0 {
            output.push(b | 0x80);
        } else {
            output.push(b);
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modular_short_small() {
        let mut buf = Vec::new();
        write_modular_short_bytes(&mut buf, 100);
        assert_eq!(buf.len(), 2);
        assert_eq!(u16::from_le_bytes([buf[0], buf[1]]), 100);
    }

    #[test]
    fn modular_short_large() {
        let mut buf = Vec::new();
        // 0x8000 requires two words
        write_modular_short_bytes(&mut buf, 0x8000);
        assert_eq!(buf.len(), 4);
        // First word has continuation flag
        let w0 = u16::from_le_bytes([buf[0], buf[1]]);
        assert_ne!(w0 & 0x8000, 0);
        // Second word has no flag
        let w1 = u16::from_le_bytes([buf[2], buf[3]]);
        assert_eq!(w1 & 0x8000, 0);
        // Reconstruct
        let lo = (w0 & 0x7FFF) as usize;
        let hi = (w1 & 0x7FFF) as usize;
        assert_eq!(lo | (hi << 15), 0x8000);
    }

    #[test]
    fn modular_short_zero() {
        let mut buf = Vec::new();
        write_modular_short_bytes(&mut buf, 0);
        assert_eq!(buf.len(), 2);
        assert_eq!(u16::from_le_bytes([buf[0], buf[1]]), 0);
    }

    #[test]
    fn modular_short_max_single_word() {
        let mut buf = Vec::new();
        write_modular_short_bytes(&mut buf, 0x7FFF);
        assert_eq!(buf.len(), 2);
        assert_eq!(u16::from_le_bytes([buf[0], buf[1]]), 0x7FFF);
    }
}
