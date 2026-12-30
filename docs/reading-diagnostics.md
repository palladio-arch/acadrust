# Read statistics and failsafe diagnostics

Both readers expose `read_with_stats`. It returns a `ReadOutcome` whose
`document` is the same document `read` yields and whose `stats` is a `ReadStats`
describing what the reader saw and what it kept. Use it when a drawing must be
accepted even though part of it did not decode, or when the record counts need
to be reported.

```rust
use acadrust::{DxfReader, DxfReaderConfiguration};

let config = DxfReaderConfiguration { failsafe: true, ..Default::default() };
let outcome = DxfReader::from_file("drawing.dxf")?
    .with_configuration(config)
    .read_with_stats()?;

let stats = &outcome.stats;
println!(
    "{} of {} source records decoded, {} skipped; {} entities, {} objects",
    stats.decoded_source_records,
    stats.source_records,
    stats.skipped_source_records,
    stats.output_entities,
    stats.output_objects,
);
for diagnostic in &stats.diagnostics {
    eprintln!("{}: {}", diagnostic.code, diagnostic.message);
}
```

For DWG, set the same mode through `DwgReadOptions` before the read:

```rust
use acadrust::{DwgReadOptions, DwgReader};

let mut reader = DwgReader::from_file_with_options("drawing.dwg", DwgReadOptions::failsafe())?;
let outcome = reader.read_with_stats()?;
```

## Reading from bytes

`DwgReader` is generic over any `Read + Seek` source, so a DWG held in memory
is read the same way a file is. `from_stream` opens the default (strict)
options and `from_stream_with_options` takes a `DwgReadOptions`:

```rust
use std::io::Cursor;

use acadrust::{DwgReadOptions, DwgReader};

let bytes: Vec<u8> = /* the file's bytes */;
let mut reader =
    DwgReader::from_stream_with_options(Cursor::new(bytes), DwgReadOptions::default());
let outcome = reader.read_with_stats()?;
```

Strict reading is the default: `DwgReadOptions::default()` has `failsafe`
unset and returns an error for a malformed file. `DwgReadOptions::failsafe()`
builds options with recovery turned on. The other options limit what a read
keeps or allocates — `with_mesh_limits` and `with_unlimited_mesh` for MESH
faces, `with_max_decompressed_bytes` and `with_max_section_bytes` for the
decompressed section budget, `with_password` for an encrypted drawing,
`with_deferred_solid_reference_point` to skip deriving AcDs solid anchors at
load time, and `without_roundtrip_data` to drop the bytes a byte-exact re-save
would otherwise keep. They are plain public fields too, so a struct literal
works:

```rust
use acadrust::DwgReadOptions;

let options = DwgReadOptions {
    failsafe: false,
    password: Some("secret".to_string()),
    ..Default::default()
};
# let _ = options;
```

## Warnings and statistics

A read opened with `read_with_stats` reports what it saw through the outcome.
`outcome.document` is the document `read` would have returned and
`outcome.stats` is the [`ReadStats`](#what-the-counters-mean) summary; anything
the read could not decode is in `stats.diagnostics` and in the document's own
`notifications`. There is no separate warning list: a warning is a diagnostic
whose severity the caller decides on.

```rust
use std::io::Cursor;

use acadrust::DwgReader;

let bytes: Vec<u8> = /* the file's bytes */;
let mut reader = DwgReader::from_stream(Cursor::new(bytes));
let outcome = reader.read_with_stats()?;

let stats = &outcome.stats;
println!(
    "{} decoded, {} skipped, {} entities, {} objects",
    stats.decoded_source_records,
    stats.skipped_source_records,
    stats.output_entities,
    stats.output_objects,
);
for diagnostic in &stats.diagnostics {
    eprintln!("{}: {}", diagnostic.code, diagnostic.message);
}
```

## Model-space entities

`model_space_entities` iterates the primary drawable set — the entities of the
`*Model_Space` block, which is what a CAD application renders by default.
`entities()` iterates every entity in the document, and `entities_in_block`
takes a block name. Each entity exposes its handle and layer through the
`Entity` trait (`handle()`, `layer()`), and `bounding_box()` gives its extent;
per-class fields such as `Line::start`/`end` or `Circle::center` are on the
typed struct. This enumerates model-space entities with their handle, layer and
bounding box:

```rust
use std::io::Cursor;

use acadrust::{DwgReader, Entity, EntityType};

let bytes: Vec<u8> = /* the file's bytes */;
let document = DwgReader::from_stream(Cursor::new(bytes)).read()?;

for entity in document.model_space_entities() {
    let common = entity.common();
    let bounds = entity.bounding_box();
    println!(
        "{:X} on layer {:?}: {:?} .. {:?}",
        common.handle.value(),
        common.layer,
        bounds.min,
        bounds.max,
    );
    if let EntityType::Line(line) = entity {
        println!("  line {} -> {}", line.start, line.end);
    }
}
```

`bounding_box()` is the portable way to get points from any entity; reach for a
variant match (`if let EntityType::Line(..)`, `Circle(..)`, and so on) when the
class-specific points are needed.

## What the counters mean

`ReadStats` counts records, not entities, so the input and output sides are not
directly comparable.

- `source_records` — records the source declares. For DWG this is the entry
  count of the handle map; DXF counts the records it walked. The DXF value is
  the number decoded plus the number skipped.
- `decoded_source_records` — source records that became an entity, object or
  table record of their own.
- `skipped_source_records` — source records that could not be read or decoded
  and were dropped.
- `consumed_source_records`, `ignored_source_records` — DWG only. `consumed`
  records were folded into another record or into document state (table control
  objects, polyline vertices and SEQENDs, block attributes, records that only
  set document values). `ignored` records are object types unused by design.
- `output_entities`, `output_objects`, `output_table_records` — records the
  resulting document holds. `output_records()` returns their sum.
- `source_format`, `source_version`, `maintenance_version` — what was read.
- `recovery_mode`, `stream_completed`, `record_stream_read` — how far the read
  got. `has_usable_drawing_data()` is `true` only when the record stream was
  read, the source declared records and at least one decoded.
- `recovered_errors` — the document's notification error count; `recovered()`
  reports whether it is non-zero.
- `source_sections` — sections seen.
- `diagnostics` — see below.

## Diagnostics

A `ReadDiagnostic` carries a `code`, a `stage` (`FileHeader`, `Classes`,
`Header`, `Handles`, `Objects`, `RecordStream` or `Section`), a `message`, and,
when known, the `section`, `source_offset`/`source_offset_basis`, `source_line`
and `record_handle`, plus the record's `record_type`. The list is bounded:
`MAX_READ_DIAGNOSTICS` (1000) entries are kept, the last replaced by an
entry whose code is `diagnostic-limit-reached`, and a message longer than 2000
characters is truncated.

`part-not-written-back` is given once for each part of a DWG file that a file
written from the drawing does not hold as it was and that the library cannot
give back: a macro project that a save leaves out or writes with other bytes
than the file has, or that the read could not compare with what a save writes,
since it had no room left or the part is damaged, a signature, a part under a
name or a number that the library does not know, a part that the file names more
than once, for each entry that the reader does not take, or a list of referenced
files that is named more than once or stored in a way that the library does not
write. It is also given for
`AcDb:AuxHeader`, the drawing's second header, from R2000 on, where the reader
cannot keep it whole: a save then writes a new one, with the save counts of the
file or, where those cannot be read, with those of a new drawing. Before R2000 it
is given for that part wherever the file lists one, since a save leaves it out
there. `section` is
the part's name, or its number, or its place in the file's list where it has
neither; the message gives its length as well. The read goes on.

`CadDocument::dwg_unwritten_parts()` lists the same parts, whole however many
there are. It also holds the parts that the library leaves out on purpose, each
with the reason; those get no diagnostic.

## Failsafe mode

Strict reading (the default) returns an error for a malformed file. Failsafe
mode recovers as much as it can:

- `DxfReaderConfiguration::failsafe` and `DwgReadOptions::failsafe` enable it;
  `DwgReadOptions::failsafe()` builds DWG options with it set.
- File-header errors are caught and a partial document is returned rather than
  propagated.
- Missing or unreadable DWG pages and sections are skipped instead of aborting.
- Errors are reported through `ReadStats::diagnostics` and the document's
  notification collection, not thrown.
- `recover()` always enables failsafe parsing for a damaged-file repair.

Failsafe does not make an unsupported record supported: a record whose framing
or metadata is readable but whose payload is not modelled is preserved as a raw
object with a diagnostic even in strict mode. Failsafe only decides whether a
failure aborts the read or is recorded and stepped over.

## Reading a drawing as it is stored

The DWG reader rebuilds some of what a file stores: it puts the copies of an
annotative object together, turns hatches of release 14 into hatches, merges the
lines of a multiline attribute, restores styles from round-trip records and
makes records that the file lacks. To write a drawing back with the objects its
file holds, ask for the stored form:

```rust
use acadrust::DwgReader;

let document = DwgReader::from_file("drawing.dwg")?.with_stored_form().read()?;
assert!(document.is_read_as_stored());
```

The reader then adds no object, takes none out and gives none another handle or
kind. Values may still be set right. A drawing that cannot be read so ends the
read with an error that names what was found: a part that the file does not
supply whole, a record that the document has no place for, a record that a save
would write as another kind or leave out, one that it would add, one with other
own data than the file has, or a part for which the ordinary read gives
`part-not-written-back`. The one exception is
`AcDb:AuxHeader`: where the file supplies it and the reader cannot keep it, for
what it holds or for its length, or where a save leaves it out before R2000, this
read gives the diagnostic too and goes on.
Own data are asked for before AC1018 alone, of every solid, region, body and
surface, every step of a solid's history and every body that an associative action
takes. They are what a record has beside the data of every record, such as layer,
colour and extended data, and beside its references. A drawing that is refused for
them can be read in the ordinary way to look at it. This check does not stand in
an ordinary read: a save after one is not held by it and can write the record with
other own data. The records that this library itself keeps beside a surface or a
loft's step, under names that begin with `CADCODEC_`, are not asked. A save makes
them anew from what the reading took from them and from the surface or the step,
and leaves out what else they hold.
A macro project, `AcDb:VBAProject`, ends this read also where the ordinary read
tells nothing of it, since a save then writes the same bytes.
The failsafe mode, `recover()` and the formats before AC1012 do not offer it.
Stop on every error of such a read. The text of an error is for a reader's eyes
and not for a program.

A save of the drawing as DWG in the same format holds back seven preparations for
the records that the file held and that nobody changed since:

- the dictionaries kept for the lines of a multiline attribute are not dropped;
- the round-trip records of visual and table styles are not folded into them;
- a layout that was never opened gets no viewport;
- a multileader style without a version mark gets none;
- a plain dictionary of plot style names stays plain;
- a sun in a format before R2007 is not taken out, nor what it owns;
- a lofted surface that held its curves in its own record alone gets no second
  record of them, also after a change to the surface.

What else was added or changed is prepared as in any save, and so is every record in
a save as DXF or in another format. This is no promise of equal bytes: records
are encoded anew, and what every save leaves out, such as spatial and layer
indexes, is left out here too.

To see what a save would write, such a read prepares one at its end and encodes
every record once. That takes time, and the encoded records are held beside the
drawing while it lasts: no limit on unpacked bytes bounds them. A drawing that
cannot be saved at all is refused with the reason. The read also holds each part of the file against what the file states before it reads
the drawing. A caller who limits the unpacked bytes with
`with_max_decompressed_bytes` has to allow for each part once, for the small
parts that are written back as they were read a second time, for eight bytes for
each page that the file lists, and for the size of the preview beside what the
file's maps took.

After an ordinary read `CadDocument::dwg_rebuildings()` names the rebuildings of
annotative objects, hatches of release 14, visual styles and table styles that
found something in the file and changed it.
