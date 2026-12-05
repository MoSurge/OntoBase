//! VTXF v1 using the canonical Vortex encodings. Only the FlatBuffers builders manipulate offsets.
use super::{FORMATS, MAX_CHUNKS, MAX_COLUMNS, MAX_FILE, MAX_ROWS, WireResult as Result};
use arrow_array::{Array, ArrayRef, BinaryArray, ListArray, RecordBatch, StringArray};
use arrow_schema::{DataType as D, Field, Fields};
use flatbuffers::{FlatBufferBuilder as Builder, TableFinishedWIPOffset, WIPOffset};
use std::collections::BTreeSet;
type Table = WIPOffset<TableFinishedWIPOffset>;
fn finish(mut b: Builder<'_>, table: Table) -> Vec<u8> {
    b.finish_minimal(table);
    b.finished_data().to_vec()
}

fn spec(b: &mut Builder<'_>, id: &str) -> Table {
    let id = b.create_string(id);
    let t = b.start_table();
    b.push_slot_always(4, id);
    b.end_table(t)
}

fn postscript(sections: &[(u64, u32); 3]) -> Vec<u8> {
    let mut b = Builder::new();
    let locators = sections.map(|(start, length)| {
        let t = b.start_table();
        b.push_slot(4, start, 0);
        b.push_slot(6, length, 0);
        b.push_slot(8, 3_u8, 0);
        b.end_table(t)
    });
    let root = b.start_table();
    for (field, section) in [4, 6, 10].into_iter().zip(locators) {
        b.push_slot_always(field, section);
    }
    let root = b.end_table(root);
    finish(b, root)
}

fn dtype(b: &mut Builder<'_>, ty: &D, nullable: bool, depth: usize) -> Result<Table> {
    if depth > 8 {
        return Err("nested Vortex type exceeds depth limit".into());
    }
    let (id, t) = match ty {
        D::UInt64 | D::Int64 | D::Float64 | D::UInt32 | D::Int32 => {
            let p = match ty {
                D::UInt64 => 3,
                D::Int64 => 7,
                D::Float64 => 10,
                D::UInt32 => 2,
                _ => 6,
            };
            let t = b.start_table();
            b.push_slot(4, p as u8, 0);
            b.push_slot(6, nullable, false);
            (3, b.end_table(t))
        }
        D::Decimal128(p, s) if *p > 0 && *p <= 38 && *s >= 0 && *s as u8 <= *p => {
            let t = b.start_table();
            b.push_slot(4, *p, 0);
            b.push_slot(6, *s, 0);
            b.push_slot(8, nullable, false);
            (4, b.end_table(t))
        }
        D::Boolean | D::Utf8 | D::Binary => {
            let t = b.start_table();
            b.push_slot(4, nullable, false);
            (
                match ty {
                    D::Boolean => 2,
                    D::Utf8 => 5,
                    _ => 6,
                },
                b.end_table(t),
            )
        }
        D::List(item) if item.name() == "item" => {
            let elem = dtype(b, item.data_type(), item.is_nullable(), depth + 1)?;
            let t = b.start_table();
            b.push_slot_always(4, elem);
            b.push_slot(6, nullable, false);
            (8, b.end_table(t))
        }
        D::Struct(fields) if depth == 0 => {
            if fields.is_empty() || fields.len() > MAX_COLUMNS {
                return Err("Vortex column limit".into());
            }
            let mut names = Vec::new();
            let mut children = Vec::new();
            let mut seen = BTreeSet::new();
            for f in fields {
                if f.name().is_empty()
                    || f.name().len() > 256
                    || !seen.insert(f.name())
                    || !f.metadata().is_empty()
                {
                    return Err("invalid or ambiguous field".into());
                }
                names.push(b.create_string(f.name()));
                children.push(dtype(b, f.data_type(), f.is_nullable(), depth + 1)?);
            }
            let names = b.create_vector(&names);
            let children = b.create_vector(&children);
            let t = b.start_table();
            b.push_slot_always(4, names);
            b.push_slot_always(6, children);
            (7, b.end_table(t))
        }
        _ => return Err("unsupported Vortex logical type".into()),
    };
    let d = b.start_table();
    b.push_slot(4, id as u8, 0);
    b.push_slot_always(6, t);
    Ok(b.end_table(d))
}

#[derive(Default)]
struct Segment {
    data: Vec<u8>,
    buffers: Vec<u64>,
}
impl Segment {
    fn buffer(&mut self, bytes: &[u8], align: u8) -> Result<u16> {
        let start = self.data.len().next_multiple_of(1 << align);
        let pad = start - self.data.len();
        if start
            .checked_add(bytes.len())
            .is_none_or(|end| end > MAX_FILE)
        {
            return Err("warm segment byte budget".into());
        }
        let id = u16::try_from(self.buffers.len())?;
        self.buffers.push(
            (u64::try_from(bytes.len())? << 32) | (u64::from(align) << 16) | u64::try_from(pad)?,
        );
        self.data.resize(start, 0);
        self.data.extend_from_slice(bytes);
        Ok(id)
    }
}

fn node(b: &mut Builder<'_>, enc: u16, meta: &[u8], children: &[Table], buffers: &[u16]) -> Table {
    let meta = b.create_vector(meta);
    let children = b.create_vector(children);
    let buffers = b.create_vector(buffers);
    let t = b.start_table();
    b.push_slot(4, enc, 0);
    b.push_slot_always(6, meta);
    b.push_slot_always(8, children);
    b.push_slot_always(10, buffers);
    b.end_table(t)
}
fn varint(mut n: usize, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push((n as u8 & 127) | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn bits(len: usize, mut get: impl FnMut(usize) -> bool) -> Vec<u8> {
    let mut bytes = vec![0; len.div_ceil(8)];
    for i in 0..len {
        if get(i) {
            bytes[i / 8] |= 1 << (i % 8);
        }
    }
    bytes
}
fn offsets(b: &mut Builder<'_>, s: &mut Segment, raw: &[i32]) -> Result<Table> {
    let base = raw[0];
    let mut bytes = Vec::with_capacity(raw.len() * 4);
    for x in raw {
        bytes.extend((x - base).to_le_bytes());
    }
    Ok(node(b, 1, &[], &[], &[s.buffer(&bytes, 2)?]))
}
fn array(b: &mut Builder<'_>, s: &mut Segment, a: &ArrayRef, f: &Field) -> Result<Table> {
    let mut kids = Vec::new();
    let mut bufs = Vec::new();
    let mut meta = Vec::new();
    let len = a.len();
    let enc = match f.data_type() {
        D::Boolean => {
            let vals = a
                .as_any()
                .downcast_ref::<arrow_array::BooleanArray>()
                .ok_or("bool")?;
            bufs.push(s.buffer(&bits(len, |i| vals.is_valid(i) && vals.value(i)), 0)?);
            2
        }
        D::Decimal128(_, _) | D::UInt32 | D::Int32 | D::UInt64 | D::Int64 | D::Float64 => {
            let decimal = matches!(f.data_type(), D::Decimal128(_, _));
            let align = if decimal {
                4
            } else if matches!(f.data_type(), D::UInt32 | D::Int32) {
                2
            } else {
                3
            };
            let d = a.to_data();
            let bytes = &d.buffers()[0];
            let start = d.offset() << align;
            bufs.push(s.buffer(&bytes[start..start + (len << align)], align)?);
            if a.null_count() > 0 {
                let base = s.data.len() - (len << align);
                for i in 0..len {
                    if a.is_null(i) {
                        s.data[base + (i << align)..base + ((i + 1) << align)].fill(0);
                    }
                }
            }
            if let D::Decimal128(precision, _) = f.data_type() {
                a.as_any()
                    .downcast_ref::<arrow_array::Decimal128Array>()
                    .ok_or("decimal")?
                    .validate_decimal_precision(*precision)?;
            }
            if decimal {
                meta.extend([8, 4]);
                4
            } else {
                1
            }
        }
        D::Utf8 | D::Binary => {
            let (raw, values) = if let Some(v) = a.as_any().downcast_ref::<StringArray>() {
                (v.value_offsets(), v.value_data())
            } else {
                let v = a.as_any().downcast_ref::<BinaryArray>().ok_or("binary")?;
                (v.value_offsets(), v.value_data())
            };
            if (0..len).any(|i| a.is_null(i) && raw[i] != raw[i + 1]) {
                let mut data = Vec::new();
                let mut pos = vec![0];
                for i in 0..len {
                    if a.is_valid(i) {
                        data.extend_from_slice(&values[raw[i] as usize..raw[i + 1] as usize]);
                    }
                    pos.push(i32::try_from(data.len())?);
                }
                bufs.push(s.buffer(&data, 0)?);
                kids.push(offsets(b, s, &pos)?);
            } else {
                bufs.push(s.buffer(&values[raw[0] as usize..raw[len] as usize], 0)?);
                kids.push(offsets(b, s, raw)?);
            }
            meta.extend([8, 6]);
            3
        }
        D::List(item) => {
            let l = a.as_any().downcast_ref::<ListArray>().ok_or("list")?;
            let raw = l.value_offsets();
            let start = raw[0] as usize;
            let mut count = raw[len] as usize - start;
            if count > MAX_FILE / 4 {
                return Err("list element budget".into());
            }
            if (0..len).any(|i| a.is_null(i) && raw[i] != raw[i + 1]) {
                let mut keep = vec![false; count];
                let mut pos = vec![0i32];
                for i in 0..len {
                    let n = if a.is_valid(i) {
                        let r = raw[i] as usize - start..raw[i + 1] as usize - start;
                        let n = r.len();
                        keep[r].fill(true);
                        n
                    } else {
                        0
                    };
                    pos.push(pos[i] + i32::try_from(n)?);
                }
                let filtered = arrow_select::filter::filter(
                    &*l.values().slice(start, count),
                    &arrow_array::BooleanArray::from(keep),
                )?;
                count = filtered.len();
                kids.push(array(b, s, &filtered, item)?);
                kids.push(offsets(b, s, &pos)?);
            } else {
                kids.push(array(b, s, &l.values().slice(start, count), item)?);
                kids.push(offsets(b, s, raw)?);
            }
            meta.push(8);
            varint(count, &mut meta);
            meta.extend([16, 6]);
            5
        }
        _ => return Err("unsupported array type".into()),
    };
    if a.null_count() > 0 {
        if !f.is_nullable() {
            return Err("null in required field".into());
        }
        let id = s.buffer(&bits(len, |i| a.is_valid(i)), 0)?;
        kids.push(node(b, 2, &[], &[], &[id]));
    }
    Ok(node(b, enc, &meta, &kids, &bufs))
}

fn segment(batch: &RecordBatch) -> Result<Vec<u8>> {
    let mut s = Segment::default();
    let mut b = Builder::new();
    let mut children = Vec::new();
    for (a, f) in batch.columns().iter().zip(batch.schema().fields()) {
        children.push(array(&mut b, &mut s, a, f)?);
    }
    let root = node(&mut b, 0, &[], &children, &[]);
    let refs = b.create_vector(&s.buffers);
    let t = b.start_table();
    b.push_slot_always(4, root);
    b.push_slot_always(6, refs);
    let t = b.end_table(t);
    let tree = finish(b, t);
    s.data.extend(&tree);
    s.data.extend(u32::try_from(tree.len())?.to_le_bytes());
    Ok(s.data)
}

fn layout(batches: &[RecordBatch]) -> Result<Vec<u8>> {
    let mut b = Builder::new();
    let mut nodes = Vec::new();
    let empty = b.create_vector::<u8>(&[]);
    for (i, x) in batches.iter().enumerate() {
        let ids = b.create_vector(&[u32::try_from(i)?]);
        let t = b.start_table();
        b.push_slot(6, x.num_rows() as u64, 0);
        b.push_slot_always(8, empty);
        b.push_slot_always(12, ids);
        nodes.push(b.end_table(t));
    }
    let root = if nodes.len() == 1 {
        nodes[0]
    } else {
        let children = b.create_vector(&nodes);
        let t = b.start_table();
        b.push_slot(4, 1_u16, 0);
        b.push_slot(
            6,
            batches.iter().map(|a| a.num_rows() as u64).sum::<u64>(),
            0,
        );
        b.push_slot_always(8, empty);
        b.push_slot_always(10, children);
        b.end_table(t)
    };
    Ok(finish(b, root))
}
fn footer(segments: &[(u64, u32)]) -> Vec<u8> {
    let mut b = Builder::new();
    let enc: Vec<_> = FORMATS.iter().map(|s| spec(&mut b, s)).collect();
    let arrays = b.create_vector(&enc);
    let flat = spec(&mut b, "vortex.flat");
    let chunked = spec(&mut b, "vortex.chunked");
    let layouts = b.create_vector(&[flat, chunked]);
    b.start_vector::<u64>(2 * segments.len());
    for &(pos, n) in segments.iter().rev() {
        b.push(u64::from(n) | (4_u64 << 32));
        b.push(pos);
    }
    let segments = b.end_vector::<u64>(segments.len());
    let t = b.start_table();
    b.push_slot_always(4, arrays);
    b.push_slot_always(6, layouts);
    b.push_slot_always(8, segments);
    let t = b.end_table(t);
    finish(b, t)
}
pub(super) fn encode(batches: &[RecordBatch]) -> Result<Vec<u8>> {
    let first = batches.first().ok_or("missing Vortex batch")?;
    let schema = first.schema();
    if !cfg!(target_endian = "little") || batches.len() > MAX_CHUNKS || !schema.metadata.is_empty()
    {
        return Err("unsupported Vortex batch layout".into());
    }
    let mut b = Builder::new();
    let dt = dtype(
        &mut b,
        &D::Struct(Fields::from(schema.fields().to_vec())),
        false,
        0,
    )?;
    let dt = finish(b, dt);
    let mut file = b"VTXF".to_vec();
    let mut segments = Vec::new();
    for x in batches {
        if x.num_rows() > MAX_ROWS || x.schema() != schema {
            return Err("inconsistent or oversized batch".into());
        }
        let bytes = segment(x)?;
        let start = file.len().next_multiple_of(16);
        if start + bytes.len() > MAX_FILE {
            return Err("warm file byte budget".into());
        }
        file.resize(start, 0);
        segments.push((start as u64, u32::try_from(bytes.len())?));
        file.extend(bytes);
    }
    let mut locations = [(0, 0); 3];
    for (loc, bytes) in locations
        .iter_mut()
        .zip([dt, layout(batches)?, footer(&segments)])
    {
        file.resize(file.len().next_multiple_of(8), 0);
        *loc = (file.len() as u64, u32::try_from(bytes.len())?);
        file.extend(bytes);
    }
    let ps = postscript(&locations);
    file.extend(&ps);
    file.extend(1_u16.to_le_bytes());
    file.extend(u16::try_from(ps.len())?.to_le_bytes());
    file.extend(b"VTXF");
    if file.len() > MAX_FILE {
        return Err("file budget".into());
    }
    Ok(file)
}
