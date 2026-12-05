//! Bounds-checked reader of the standard encodings emitted by this writer.
use super::{FORMATS, MAX_CHUNKS, MAX_COLUMNS, MAX_FILE, MAX_ROWS, WireResult as Result};
use arrow_array::{ArrayRef, RecordBatch, make_array};
use arrow_buffer::{BooleanBuffer, Buffer, MutableBuffer, NullBuffer};
use arrow_data::ArrayData;
use arrow_schema::{DataType as D, Field, Fields, Schema};
use std::{collections::BTreeSet, fs::File, io::Read, ops::Range, path::Path, sync::Arc};
const BAD: &str = "invalid or unsupported VTXF v1 block";
#[derive(Clone, Copy)]
struct Fb<'a>(&'a [u8]);

impl<'a> Fb<'a> {
    fn bytes(self, at: usize, len: usize) -> Result<&'a [u8]> {
        self.0
            .get(at..at.checked_add(len).ok_or(BAD)?)
            .ok_or(BAD.into())
    }
    fn u16(self, at: usize) -> Result<usize> {
        Ok(u16::from_le_bytes(self.bytes(at, 2)?.try_into()?).into())
    }
    fn u32(self, at: usize) -> Result<usize> {
        Ok(usize::try_from(u32::from_le_bytes(
            self.bytes(at, 4)?.try_into()?,
        ))?)
    }
    fn u64(self, at: usize) -> Result<usize> {
        Ok(usize::try_from(u64::from_le_bytes(
            self.bytes(at, 8)?.try_into()?,
        ))?)
    }
    fn follow(self, at: usize) -> Result<usize> {
        let delta = self.u32(at)?;
        if delta < 4 {
            return Err(BAD.into());
        }
        let target = at.checked_add(delta).ok_or(BAD)?;
        self.bytes(target, 4)?;
        Ok(target)
    }
    fn slot(self, table: usize, index: usize) -> Result<Option<usize>> {
        let back = i32::from_le_bytes(self.bytes(table, 4)?.try_into()?);
        let v = usize::try_from(i64::try_from(table)? - i64::from(back))?;
        let vlen = self.u16(v)?;
        let olen = self.u16(v + 2)?;
        if vlen < 4 || olen < 4 {
            return Err(BAD.into());
        }
        self.bytes(v, vlen)?;
        self.bytes(table, olen)?;
        let entry = 4 + 2 * index;
        if entry + 2 > vlen {
            return Ok(None);
        }
        let offset = self.u16(v + entry)?;
        if offset == 0 {
            return Ok(None);
        }
        if offset < 4 || offset >= olen {
            return Err(BAD.into());
        }
        Ok(Some(table + offset))
    }
    fn required(self, t: usize, i: usize) -> Result<usize> {
        self.slot(t, i)?.ok_or(BAD.into())
    }
    fn reference(self, t: usize, i: usize) -> Result<usize> {
        self.follow(self.required(t, i)?)
    }
    fn byte(self, t: usize, i: usize) -> Result<u8> {
        match self.slot(t, i)? {
            Some(at) => Ok(self.bytes(at, 1)?[0]),
            None => Ok(0),
        }
    }
    fn short(self, t: usize, i: usize) -> Result<usize> {
        self.slot(t, i)?.map_or(Ok(0), |at| self.u16(at))
    }
    fn vector(self, t: usize, i: usize, width: usize, limit: usize) -> Result<Vec<usize>> {
        let Some(field) = self.slot(t, i)? else {
            return Ok(Vec::new());
        };
        let v = self.follow(field)?;
        let n = self.u32(v)?;
        if n > limit {
            return Err(BAD.into());
        }
        let start = v + 4;
        self.bytes(start, n.checked_mul(width).ok_or(BAD)?)?;
        Ok((0..n).map(|index| start + width * index).collect())
    }
    fn text(self, vector_element: usize) -> Result<&'a str> {
        let at = self.follow(vector_element)?;
        let n = self.u32(at)?;
        if n > 256 || self.bytes(at + 4 + n, 1)? != [0] {
            return Err(BAD.into());
        }
        Ok(std::str::from_utf8(self.bytes(at + 4, n)?)?)
    }
}

fn bucket(f: Fb<'_>, ps: usize, slot: usize, limit: usize) -> Result<Range<usize>> {
    let t = f.reference(ps, slot)?;
    let start = f.u64(f.required(t, 0)?)?;
    let size = f.u32(f.required(t, 1)?)?;
    let end = start.checked_add(size).ok_or(BAD)?;
    if end > limit
        || start < 8
        || size < 4
        || f.byte(t, 2)? != 3
        || f.slot(t, 3)?.is_some()
        || f.slot(t, 4)?.is_some()
    {
        return Err(BAD.into());
    }
    Ok(start..end)
}

fn ids<'a>(f: Fb<'a>, root: usize, i: usize) -> Result<Vec<&'a str>> {
    f.vector(root, i, 4, 64)?
        .into_iter()
        .map(|at| {
            let table = f.follow(at)?;
            f.text(f.required(table, 0)?)
        })
        .collect()
}

pub(crate) fn load(path: &Path) -> Result<Buffer> {
    let mut file = File::open(path)?;
    let count = usize::try_from(file.metadata()?.len())?;
    if count > MAX_FILE {
        return Err(BAD.into());
    }
    let mut memory = MutableBuffer::from_len_zeroed(count);
    file.read_exact(memory.as_slice_mut())?;
    Ok(memory.into())
}

fn schema(f: Fb<'_>) -> Result<Fields> {
    let t = f.follow(0)?;
    let s = f.reference(t, 1)?;
    if f.byte(t, 0)? != 7 || f.byte(s, 2)? != 0 {
        return Err(BAD.into());
    }
    let names = f.vector(s, 0, 4, MAX_COLUMNS)?;
    let types = f.vector(s, 1, 4, MAX_COLUMNS)?;
    if names.is_empty() || names.len() != types.len() {
        return Err(BAD.into());
    }
    let mut unique = BTreeSet::new();
    let mut fields = Vec::new();
    for (name, d) in names.into_iter().zip(types) {
        let name = f.text(name)?;
        if name.is_empty() || !unique.insert(name) {
            return Err(BAD.into());
        }
        fields.push(field(f, f.follow(d)?, name, 1)?);
    }
    Ok(fields.into())
}
fn field(f: Fb<'_>, t: usize, name: &str, depth: usize) -> Result<Field> {
    if depth > 8 {
        return Err(BAD.into());
    }
    let s = f.reference(t, 1)?;
    let (d, n) = match f.byte(t, 0)? {
        2 => (D::Boolean, 0),
        3 => (
            match f.byte(s, 0)? {
                2 => D::UInt32,
                3 => D::UInt64,
                6 => D::Int32,
                7 => D::Int64,
                10 => D::Float64,
                _ => return Err(BAD.into()),
            },
            1,
        ),
        4 => {
            let p = f.byte(s, 0)?;
            let scale = f.byte(s, 1)?;
            if p == 0 || p > 38 || scale > p {
                return Err(BAD.into());
            }
            (D::Decimal128(p, scale as i8), 2)
        }
        5 => (D::Utf8, 0),
        6 => (D::Binary, 0),
        8 => (
            D::List(Arc::new(field(f, f.reference(s, 0)?, "item", depth + 1)?)),
            1,
        ),
        _ => return Err(BAD.into()),
    };
    let n = f.byte(s, n)?;
    if n > 1 {
        return Err(BAD.into());
    }
    Ok(Field::new(name, d, n == 1))
}
fn metadata(f: Fb<'_>, n: usize) -> Result<Vec<u8>> {
    f.vector(n, 1, 1, 24)?
        .into_iter()
        .map(|at| Ok(f.bytes(at, 1)?[0]))
        .collect()
}
struct Nodes<'a> {
    f: Fb<'a>,
    bufs: Vec<Buffer>,
}
impl Nodes<'_> {
    fn buf(&self, t: usize) -> Result<Buffer> {
        let ids = self.f.vector(t, 3, 2, 1)?;
        if ids.len() != 1 {
            return Err(BAD.into());
        }
        self.bufs
            .get(self.f.u16(ids[0])?)
            .cloned()
            .ok_or(BAD.into())
    }
    fn validity(
        &self,
        children: &[usize],
        expected: usize,
        len: usize,
        nullable: bool,
    ) -> Result<Option<NullBuffer>> {
        if children.len() == expected {
            return Ok(None);
        }
        if !nullable || children.len() != expected + 1 {
            return Err(BAD.into());
        }
        let child = self.f.follow(children[expected])?;
        if self.f.short(child, 0)? != 2
            || !metadata(self.f, child)?.is_empty()
            || !self.f.vector(child, 2, 4, 0)?.is_empty()
        {
            return Err(BAD.into());
        }
        let buf = self.buf(child)?;
        if buf.len() != len.div_ceil(8) {
            return Err(BAD.into());
        }
        Ok(Some(NullBuffer::new(BooleanBuffer::new(buf, 0, len))))
    }
    fn offsets(&self, at: usize, len: usize) -> Result<Buffer> {
        let n = self.f.follow(at)?;
        if self.f.short(n, 0)? != 1
            || !metadata(self.f, n)?.is_empty()
            || !self.f.vector(n, 2, 4, 0)?.is_empty()
        {
            return Err(BAD.into());
        }
        let b = self.buf(n)?;
        if b.len() != (len + 1) * 4 || !(b.as_ptr() as usize).is_multiple_of(4) {
            return Err(BAD.into());
        }
        Ok(b)
    }
    fn col(&self, n: usize, field: &Field, len: usize) -> Result<ArrayRef> {
        let f = self.f;
        let enc = f.short(n, 0)?;
        let m = metadata(f, n)?;
        let kids = f.vector(n, 2, 4, 3)?;
        let dt = field.data_type();
        let mut a = ArrayData::builder(dt.clone()).len(len);
        let base = match (dt, enc) {
            (D::Boolean, 2)
            | (D::UInt32 | D::Int32 | D::Int64 | D::UInt64 | D::Float64, 1)
            | (D::Decimal128(_, _), 4) => {
                if (enc == 4 && m != [8, 4]) || (enc != 4 && !m.is_empty()) {
                    return Err(BAD.into());
                }
                let b = self.buf(n)?;
                let width = match dt {
                    D::UInt32 | D::Int32 => 4,
                    D::Decimal128(_, _) => 16,
                    D::Boolean => 1,
                    _ => 8,
                };
                let bytes = if enc == 2 {
                    len.div_ceil(8)
                } else {
                    len.checked_mul(width).ok_or(BAD)?
                };
                if b.len() != bytes || !(b.as_ptr() as usize).is_multiple_of(width) {
                    return Err(BAD.into());
                }
                a = a.add_buffer(b);
                0
            }
            (D::Utf8 | D::Binary, 3) if m == [8, 6] && !kids.is_empty() => {
                let offsets = self.offsets(kids[0], len)?;
                let b = self.buf(n)?;
                if i32::from_le_bytes(offsets[..4].try_into()?) != 0
                    || usize::try_from(i32::from_le_bytes(offsets[len * 4..].try_into()?))?
                        != b.len()
                {
                    return Err(BAD.into());
                }
                a = a.add_buffer(offsets).add_buffer(b);
                1
            }
            (D::List(item), 5)
                if kids.len() >= 2
                    && m.first() == Some(&8)
                    && m.ends_with(&[16, 6])
                    && m.len() >= 4 =>
            {
                if !f.vector(n, 3, 2, 0)?.is_empty() {
                    return Err(BAD.into());
                }
                let raw = &m[1..m.len() - 2];
                if raw.len() > 5
                    || raw.last().is_none_or(|v| v & 128 != 0)
                    || raw[..raw.len() - 1].iter().any(|v| v & 128 == 0)
                {
                    return Err(BAD.into());
                }
                let count = raw
                    .iter()
                    .enumerate()
                    .map(|(i, x)| u64::from(x & 127) << (7 * i))
                    .sum::<u64>();
                let count = usize::try_from(count)?;
                if count > MAX_FILE / 4 {
                    return Err(BAD.into());
                }
                let offsets = self.offsets(kids[1], len)?;
                if i32::from_le_bytes(offsets[..4].try_into()?) != 0
                    || usize::try_from(i32::from_le_bytes(offsets[len * 4..].try_into()?))? != count
                {
                    return Err(BAD.into());
                }
                let data = self.col(f.follow(kids[0])?, item, count)?.to_data();
                a = a.add_buffer(offsets).add_child_data(data);
                2
            }
            _ => return Err(BAD.into()),
        };
        let data = a
            .nulls(self.validity(&kids, base, len, field.is_nullable())?)
            .build()?;
        data.validate_full()?;
        Ok(make_array(data))
    }
}
fn batch(
    file: &Buffer,
    range: Range<usize>,
    rows: usize,
    fields: &Fields,
    projection: &[usize],
    schema: &Arc<Schema>,
) -> Result<RecordBatch> {
    let bytes = Fb(file.as_slice());
    let end = range.end.checked_sub(4).ok_or(BAD)?;
    let tree_len = bytes.u32(end)?;
    let tree = end.checked_sub(tree_len).ok_or(BAD)?;
    if tree < range.start {
        return Err(BAD.into());
    }
    let a = Fb(bytes.bytes(tree, tree_len)?);
    let t = a.follow(0)?;
    let root = a.reference(t, 0)?;
    if a.short(root, 0)? != 0
        || !metadata(a, root)?.is_empty()
        || !a.vector(root, 3, 2, 0)?.is_empty()
    {
        return Err(BAD.into());
    }
    let kids = a.vector(root, 2, 4, MAX_COLUMNS)?;
    if kids.len() != fields.len() {
        return Err(BAD.into());
    }
    let mut pos = range.start;
    let mut bufs = Vec::new();
    for spec in a.vector(t, 1, 8, u16::MAX.into())? {
        pos = pos.checked_add(a.u16(spec)?).ok_or(BAD)?;
        let len = a.u32(spec + 4)?;
        let stop = pos.checked_add(len).ok_or(BAD)?;
        let enc = a.bytes(spec + 2, 2)?;
        if enc[0] > 4 || enc[1] != 0 || !pos.is_multiple_of(1 << enc[0]) || stop > tree {
            return Err(BAD.into());
        }
        bufs.push(file.slice_with_length(pos, len));
        pos = stop;
    }
    if pos != tree {
        return Err(BAD.into());
    }
    let parser = Nodes { f: a, bufs };
    let cols = projection
        .iter()
        .map(|&i| parser.col(a.follow(kids[i])?, &fields[i], rows))
        .collect::<Result<Vec<_>>>()?;
    Ok(RecordBatch::try_new(schema.clone(), cols)?)
}
pub(super) fn decode(
    file: &Buffer,
    digest: blake3::Hash,
    columns: &[&str],
) -> Result<Vec<RecordBatch>> {
    if !cfg!(target_endian = "little")
        || !(file.as_ptr() as usize).is_multiple_of(16)
        || file.len() > MAX_FILE
        || file.len() < 16
        || blake3::hash(file) != digest
    {
        return Err(BAD.into());
    }
    let bytes = Fb(file.as_slice());
    let end = file.len() - 8;
    if bytes.bytes(0, 4)? != b"VTXF" || bytes.u16(end)? != 1 || bytes.bytes(end + 4, 4)? != b"VTXF"
    {
        return Err(BAD.into());
    }
    let start = end.checked_sub(bytes.u16(end + 2)?).ok_or(BAD)?;
    let p = Fb(&file[start..end]);
    let t = p.follow(0)?;
    if p.slot(t, 2)?.is_some() {
        return Err(BAD.into());
    }
    let d = bucket(p, t, 0, start)?;
    let l = bucket(p, t, 1, start)?;
    let ft = bucket(p, t, 3, start)?;
    if d.end > l.start || l.end > ft.start {
        return Err(BAD.into());
    }
    let fields = schema(Fb(&file[d.clone()]))?;
    let projection: Vec<usize> = if columns.is_empty() {
        (0..fields.len()).collect()
    } else {
        columns
            .iter()
            .map(|name| {
                fields
                    .iter()
                    .position(|f| f.name() == name)
                    .ok_or(BAD.into())
            })
            .collect::<Result<_>>()?
    };
    if projection.iter().copied().collect::<BTreeSet<_>>().len() != projection.len() {
        return Err(BAD.into());
    }
    let projected = Arc::new(Schema::new(
        projection
            .iter()
            .map(|&i| fields[i].clone())
            .collect::<Vec<_>>(),
    ));
    let f = Fb(&file[ft]);
    let t = f.follow(0)?;
    let arrays = ids(f, t, 0)?;
    let layouts = ids(f, t, 1)?;
    // Original v1 primitive-only files have the same array indices and use 8-byte segments.
    let primitive_profile = arrays == FORMATS[..2] && layouts == ["vortex.flat"];
    if primitive_profile {
        if fields
            .iter()
            .any(|f| f.is_nullable() || !matches!(f.data_type(), D::UInt64 | D::Int64 | D::Float64))
        {
            return Err(BAD.into());
        }
    } else if arrays != FORMATS || layouts != ["vortex.flat", "vortex.chunked"] {
        return Err(BAD.into());
    }
    let specs = f.vector(t, 2, 16, MAX_CHUNKS)?;
    let l = Fb(&file[l]);
    let root = l.follow(0)?;
    let nrows = |t| l.slot(t, 1)?.map_or(Ok(0), |at| l.u64(at));
    let roots = match l.short(root, 0)? {
        0 => vec![root],
        1 if !primitive_profile => {
            if !l.vector(root, 4, 4, 0)?.is_empty() {
                return Err(BAD.into());
            }
            l.vector(root, 3, 4, MAX_CHUNKS)?
                .into_iter()
                .map(|x| l.follow(x))
                .collect::<Result<Vec<_>>>()?
        }
        _ => return Err(BAD.into()),
    };
    if roots.len() != specs.len() || specs.is_empty() {
        return Err(BAD.into());
    }
    let mut prev = 4;
    let mut count = 0;
    let mut out = Vec::new();
    for (i, (r, s)) in roots.into_iter().zip(specs).enumerate() {
        let rows = nrows(r)?;
        let segs = l.vector(r, 4, 4, 1)?;
        if l.short(r, 0)? != 0
            || !l.vector(r, 3, 4, 0)?.is_empty()
            || !l.vector(r, 2, 1, 0)?.is_empty()
            || rows > MAX_ROWS
            || segs.len() != 1
            || l.u32(segs[0])? != i
        {
            return Err(BAD.into());
        }
        let pos = f.u64(s)?;
        let stop = pos.checked_add(f.u32(s + 8)?).ok_or(BAD)?;
        let align = if primitive_profile { 3 } else { 4 };
        if f.bytes(s + 12, 4)? != [align, 0, 0, 0]
            || pos < prev
            || !pos.is_multiple_of(1 << align)
            || stop > d.start
            || stop - pos < 8
        {
            return Err(BAD.into());
        }
        out.push(batch(
            file,
            pos..stop,
            rows,
            &fields,
            &projection,
            &projected,
        )?);
        prev = stop;
        count += rows;
    }
    if count != nrows(root)? {
        return Err(BAD.into());
    }
    Ok(out)
}
