#![forbid(unsafe_code)]

mod read;
mod write;

use arrow_buffer::Buffer;
use std::{error::Error, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Column {
    name: String,
    ptype: u8,
    bits: Vec<u64>,
}

fn column(name: &str, ptype: u8, bits: impl IntoIterator<Item = u64>) -> Column {
    Column {
        name: name.to_owned(),
        ptype,
        bits: bits.into_iter().collect(),
    }
}

fn telemetry() -> Vec<Column> {
    vec![
        column("stream_id", 3, [u64::MAX; 5]),
        column("sample_seq", 3, 0..5),
        column(
            "event_ns",
            7,
            [i64::MIN, -10, 0, 10, i64::MAX].map(|n| n as u64),
        ),
        column(
            "reading",
            10,
            [-0.0, 12.5, -1.75, 0.0, 1.0_f64].map(f64::to_bits),
        ),
    ]
}

fn objects() -> Vec<Column> {
    let mut cols = vec![column("entity", 3, [0, 42, 1 << 63, u64::MAX])];
    for p in 0..16 {
        cols.push(column(
            &format!("p_{p:08x}"),
            7,
            (0..4).map(|r| (r as i64 * 17 - p as i64) as u64),
        ));
    }
    cols
}

fn check(dir: &Path, name: &str, cols: &[Column]) -> Result<()> {
    let path = dir.join(format!("{name}.vortex"));
    let produced = write::encode(cols)?;
    let digest = blake3::hash(&produced);
    fs::write(&path, &produced)?;
    let file = read::load(&path)?;
    let base = file.as_ptr() as usize;
    let decoded = read::decode(&file, digest)?;
    drop(file);
    if decoded.columns.len() != cols.len() {
        return Err("number of decoded fields".into());
    }
    for (((key, a), expected), offset) in decoded.columns.iter().zip(cols).zip(&decoded.offsets) {
        let data = a.to_data();
        let values = &data.buffers()[0];
        let logical_type = match expected.ptype {
            3 => a.as_any().is::<arrow_array::UInt64Array>(),
            7 => a.as_any().is::<arrow_array::Int64Array>(),
            10 => a.as_any().is::<arrow_array::Float64Array>(),
            _ => false,
        };
        if !logical_type
            || key != &expected.name
            || a.len() != expected.bits.len()
            || values.as_ptr() as usize != base + offset
        {
            return Err("Arrow type, row shape or allocation ownership mismatch".into());
        }
        if !values
            .as_slice()
            .chunks_exact(8)
            .zip(&expected.bits)
            .all(|(v, word)| v == word.to_le_bytes())
        {
            return Err("decoded values differ".into());
        }
    }
    let bad_input = |input: Vec<u8>, anchor: blake3::Hash| -> Result<()> {
        if read::decode(&Buffer::from(input), anchor).is_ok() {
            return Err("accepted corrupt file".into());
        }
        Ok(())
    };
    // Recompute the test digest for structural corruptions to exercise the decoder itself.
    let mut bad_magic = produced.clone();
    bad_magic[0] ^= 1;
    let h = blake3::hash(&bad_magic);
    bad_input(bad_magic, h)?;
    let mut bad_length = produced.clone();
    let end = bad_length.len();
    bad_length[end - 6..end - 4].copy_from_slice(&u16::MAX.to_le_bytes());
    let h = blake3::hash(&bad_length);
    bad_input(bad_length, h)?;
    let mut truncated = produced.clone();
    truncated.truncate(produced.len() / 2);
    let h = blake3::hash(&truncated);
    bad_input(truncated, h)?;
    let mut data_flip = produced.clone();
    data_flip[8] ^= 1;
    bad_input(data_flip, digest)?;
    let mut misaligned = arrow_buffer::MutableBuffer::from_len_zeroed(1 + produced.len());
    misaligned.as_slice_mut()[1..].copy_from_slice(&produced);
    if read::decode(&Buffer::from(misaligned).slice(1), digest).is_ok() {
        return Err("accepted an unaligned Arrow input owner".into());
    }
    println!(
        "{name}: rows={} fields={} bytes={} blake3={digest} all_values_exact=true shared_after_owner_drop=true corruptions_rejected=4 misaligned_owner_rejected=true",
        cols[0].bits.len(),
        cols.len(),
        produced.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    let output = std::env::args_os()
        .nth(1)
        .ok_or("expected output directory")?;
    let dir = Path::new(&output);
    fs::create_dir_all(dir)?;
    check(dir, "telemetry", &telemetry())?;
    check(dir, "objects", &objects())?;
    Ok(())
}
