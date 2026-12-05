//! Uncompressed VTXF v1: one flat layout over one non-null struct array.
//! Slot ordinals follow the upstream array, dtype, layout, and footer .fbs schemas.
use crate::{Column, Result};
use flatbuffers::{FlatBufferBuilder as Builder, TableFinishedWIPOffset, WIPOffset};
use std::collections::BTreeSet;

type Table = WIPOffset<TableFinishedWIPOffset>;

fn finish(mut b: Builder<'_>, table: Table) -> Vec<u8> {
    b.finish_minimal(table);
    b.finished_data().to_vec()
}

fn dtype(cols: &[Column]) -> Vec<u8> {
    let mut b = Builder::new();
    let mut types = Vec::new();
    let mut names = Vec::new();
    for col in cols {
        names.push(b.create_string(&col.name));
        let p = b.start_table();
        b.push_slot(4, col.ptype, 0);
        let p = b.end_table(p);
        let tag = b.start_table();
        b.push_slot(4, 3_u8, 0); // Type::Primitive
        b.push_slot_always(6, p);
        types.push(b.end_table(tag));
    }
    let types = b.create_vector(&types);
    let names = b.create_vector(&names);
    let fields = b.start_table();
    b.push_slot_always(4, names);
    b.push_slot_always(6, types);
    let fields = b.end_table(fields);
    let root = b.start_table();
    b.push_slot(4, 7_u8, 0); // Type::Struct_
    b.push_slot_always(6, fields);
    let root = b.end_table(root);
    finish(b, root)
}

fn array_description(cols: &[Column], nbytes: u32) -> Result<Vec<u8>> {
    let mut b = Builder::new();
    let mut children = Vec::new();
    let empty = b.create_vector::<u8>(&[]);
    for i in 0..cols.len() {
        let index = b.create_vector(&[u16::try_from(i)?]);
        let child = b.start_table();
        b.push_slot(4, 1_u16, 0); // vortex.primitive
        b.push_slot_always(6, empty);
        b.push_slot_always(10, index);
        children.push(b.end_table(child));
    }
    let child_list = b.create_vector(&children);
    let s = b.start_table();
    b.push_slot_always(6, empty);
    b.push_slot_always(8, child_list);
    let root = b.end_table(s);
    // Buffer is the eight-byte inline tuple (u16 pad, u8 align exponent, u8 codec, u32 len).
    // Packing LE words uses the safe FlatBuffers runtime, with sufficient alignment.
    let buffer_word = (u64::from(nbytes) << 32) | (3 << 16);
    let buffers = b.create_vector(&vec![buffer_word; cols.len()]);
    let array = b.start_table();
    b.push_slot_always(4, root);
    b.push_slot_always(6, buffers);
    let array = b.end_table(array);
    Ok(finish(b, array))
}

fn layout(rows: u64) -> Vec<u8> {
    let mut b = Builder::new();
    let segments = b.create_vector(&[0_u32]);
    let empty = b.create_vector::<u8>(&[]);
    let t = b.start_table();
    b.push_slot(6, rows, 0);
    b.push_slot_always(8, empty);
    b.push_slot_always(12, segments);
    let t = b.end_table(t);
    finish(b, t)
}

fn spec(b: &mut Builder<'_>, id: &str) -> Table {
    let id = b.create_string(id);
    let t = b.start_table();
    b.push_slot_always(4, id);
    b.end_table(t)
}

fn footer(segment_len: u32) -> Vec<u8> {
    let mut b = Builder::new();
    let a = spec(&mut b, "vortex.struct");
    let p = spec(&mut b, "vortex.primitive");
    let arrays = b.create_vector(&[a, p]);
    let flat = spec(&mut b, "vortex.flat");
    let layouts = b.create_vector(&[flat]);
    // One 16-byte SegmentSpec. Reserve two aligned words but encode one struct element.
    b.start_vector::<u64>(2);
    b.push(u64::from(segment_len) | (3_u64 << 32));
    b.push(8_u64);
    let segments = b.end_vector::<u64>(1);
    let root = b.start_table();
    b.push_slot_always(4, arrays);
    b.push_slot_always(6, layouts);
    b.push_slot_always(8, segments);
    let root = b.end_table(root);
    finish(b, root)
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

pub(crate) fn encode(cols: &[Column]) -> Result<Vec<u8>> {
    let rows = cols.first().ok_or("empty schema")?.bits.len();
    if cols.len() > 64 || rows > 16_384 || cols.iter().any(|c| c.bits.len() != rows) {
        return Err("fixture row/column limits or inconsistent length".into());
    }
    let mut names = BTreeSet::new();
    for c in cols {
        if c.name.is_empty()
            || c.name.len() > 256
            || !names.insert(&c.name)
            || !matches!(c.ptype, 3 | 7 | 10)
        {
            return Err("unsupported or ambiguous column".into());
        }
    }
    let mut file = b"VTXF\0\0\0\0".to_vec();
    for column in cols {
        for word in &column.bits {
            file.extend(word.to_le_bytes());
        }
    }
    let array = array_description(cols, u32::try_from(rows * 8)?)?;
    file.extend(&array);
    file.extend(u32::try_from(array.len())?.to_le_bytes());
    let segment_len = u32::try_from(file.len() - 8)?;
    let mut locations = [(0, 0); 3];
    for (location, section) in locations.iter_mut().zip([
        dtype(cols),
        layout(u64::try_from(rows)?),
        footer(segment_len),
    ]) {
        file.resize(file.len().next_multiple_of(8), 0);
        *location = (u64::try_from(file.len())?, u32::try_from(section.len())?);
        file.extend(section);
    }
    let ps = postscript(&locations);
    file.extend(&ps);
    file.extend(1_u16.to_le_bytes());
    file.extend(u16::try_from(ps.len())?.to_le_bytes());
    file.extend(b"VTXF");
    Ok(file)
}
