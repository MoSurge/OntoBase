//! Checked reader for the documented little-endian flat/struct/64-bit subset.
use crate::Result;
use arrow_array::{ArrayRef, Float64Array, Int64Array, UInt64Array};
use arrow_buffer::{Buffer, MutableBuffer, ScalarBuffer};
use std::{collections::BTreeSet, fs::File, io::Read, ops::Range, path::Path, sync::Arc};

const BAD: &str = "invalid or unsupported Vortex fixture";
const MAX_FILE: usize = 16 << 20;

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

fn schema(f: Fb<'_>) -> Result<Vec<(String, u8)>> {
    let dtype = f.follow(0)?;
    let structure = f.reference(dtype, 1)?;
    if f.byte(dtype, 0)? != 7 || f.byte(structure, 2)? != 0 {
        return Err(BAD.into());
    }
    let names = f.vector(structure, 0, 4, 64)?;
    let fields = f.vector(structure, 1, 4, 64)?;
    if fields.len() != names.len() || fields.is_empty() {
        return Err(BAD.into());
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (name, field) in names.into_iter().zip(fields) {
        let name = f.text(name)?;
        let dtype = f.follow(field)?;
        let p = f.reference(dtype, 1)?;
        let kind = f.byte(p, 0)?;
        if name.is_empty()
            || !seen.insert(name)
            || f.byte(dtype, 0)? != 3
            || f.byte(p, 1)? != 0
            || !matches!(kind, 3 | 7 | 10)
        {
            return Err(BAD.into());
        }
        out.push((name.to_owned(), kind));
    }
    Ok(out)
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

pub(crate) struct Decoded {
    pub columns: Vec<(String, ArrayRef)>,
    pub offsets: Vec<usize>,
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

pub(crate) fn decode(file: &Buffer, digest: blake3::Hash) -> Result<Decoded> {
    if !cfg!(target_endian = "little")
        || (file.as_ptr() as usize) % 8 != 0
        || file.len() > MAX_FILE
        || file.len() < 16
        || blake3::hash(file.as_slice()) != digest
    {
        return Err(BAD.into());
    }
    let end = file.len() - 8;
    let bytes = Fb(file.as_slice());
    if bytes.bytes(0, 4)? != b"VTXF" || bytes.bytes(end + 4, 4)? != b"VTXF" || bytes.u16(end)? != 1
    {
        return Err(BAD.into());
    }
    let ps_start = end.checked_sub(bytes.u16(end + 2)?).ok_or(BAD)?;
    let ps = Fb(bytes.bytes(ps_start, end - ps_start)?);
    let root = ps.follow(0)?;
    if ps.slot(root, 2)?.is_some() {
        return Err(BAD.into());
    }
    let dtype = bucket(ps, root, 0, ps_start)?;
    let layout = bucket(ps, root, 1, ps_start)?;
    let footer = bucket(ps, root, 3, ps_start)?;
    if dtype.end > layout.start || layout.end > footer.start {
        return Err(BAD.into());
    }
    let types = schema(Fb(&file[dtype.clone()]))?;
    let l = Fb(&file[layout]);
    let table = l.follow(0)?;
    let rows = l.slot(table, 1)?.map_or(Ok(0), |at| l.u64(at))?;
    let seg_ids = l.vector(table, 4, 4, 1)?;
    if rows > 16_384
        || seg_ids.len() != 1
        || l.u32(seg_ids[0])? != 0
        || !l.vector(table, 2, 1, 0)?.is_empty()
        || !l.vector(table, 3, 4, 0)?.is_empty()
    {
        return Err(BAD.into());
    }
    let f = Fb(&file[footer]);
    let table_f = f.follow(0)?;
    let arrays = ids(f, table_f, 0)?;
    let layouts = ids(f, table_f, 1)?;
    if layouts.get(l.short(table, 0)?) != Some(&"vortex.flat") {
        return Err(BAD.into());
    }
    let segments = f.vector(table_f, 2, 16, 1)?;
    let seg = *segments.first().ok_or(BAD)?;
    let start = f.u64(seg)?;
    let length = f.u32(seg + 8)?;
    let stop = start.checked_add(length).ok_or(BAD)?;
    if f.bytes(seg + 12, 4)? != [3, 0, 0, 0]
        || start < 4
        || start % 8 != 0
        || stop > dtype.start
        || length < 8
    {
        return Err(BAD.into());
    }
    let tree_len = bytes.u32(stop - 4)?;
    let tree_start = (stop - 4).checked_sub(tree_len).ok_or(BAD)?;
    if tree_start < start {
        return Err(BAD.into());
    }
    let a = Fb(bytes.bytes(tree_start, tree_len)?);
    let t = a.follow(0)?;
    let node = a.reference(t, 0)?;
    if arrays.get(a.short(node, 0)?) != Some(&"vortex.struct")
        || !a.vector(node, 1, 1, 0)?.is_empty()
        || !a.vector(node, 3, 2, 0)?.is_empty()
    {
        return Err(BAD.into());
    }
    let nodes = a.vector(node, 2, 4, 64)?;
    let buffers = a.vector(t, 1, 8, 64)?;
    if nodes.len() != types.len() || buffers.len() != types.len() {
        return Err(BAD.into());
    }
    let mut offset = start;
    let mut columns = Vec::new();
    let mut offsets = Vec::new();
    for (i, (((name, kind), child), buffer)) in
        types.into_iter().zip(nodes).zip(buffers).enumerate()
    {
        let child = a.follow(child)?;
        let indices = a.vector(child, 3, 2, 1)?;
        if arrays.get(a.short(child, 0)?) != Some(&"vortex.primitive")
            || indices.len() != 1
            || a.u16(indices[0])? != i
            || !a.vector(child, 1, 1, 0)?.is_empty()
            || !a.vector(child, 2, 4, 0)?.is_empty()
        {
            return Err(BAD.into());
        }
        let n = a.u32(buffer + 4)?;
        offset = offset.checked_add(a.u16(buffer)?).ok_or(BAD)?;
        if a.bytes(buffer + 2, 2)? != [3, 0]
            || offset % 8 != 0
            || n != rows * 8
            || offset.checked_add(n).ok_or(BAD)? > tree_start
        {
            return Err(BAD.into());
        }
        let slice = file.slice_with_length(offset, n);
        let col: ArrayRef = match kind {
            3 => Arc::new(UInt64Array::new(ScalarBuffer::from(slice), None)),
            7 => Arc::new(Int64Array::new(ScalarBuffer::from(slice), None)),
            10 => Arc::new(Float64Array::new(ScalarBuffer::from(slice), None)),
            _ => return Err(BAD.into()),
        };
        columns.push((name, col));
        offsets.push(offset);
        offset += n;
    }
    Ok(Decoded { columns, offsets })
}
