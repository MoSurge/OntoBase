//! Emit the exact production coefficients for the frozen candidate-ceiling probe.
use ontobase_segment::vector::v3::{MuveraConfig, RerankPolicy, SlotSpec};
use ontobase_traits::{
    PredId,
    media_v2::{FieldFormat, VectorMetric},
};
use std::{env, error::Error, fs};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [repeats, hash_bits, projection, out] = args.as_slice() else {
        return Err("expected repeats hash_bits projection output.bin".into());
    };
    let config = MuveraConfig {
        repeats: repeats.parse()?,
        hash_bits: hash_bits.parse()?,
        projection: projection.parse()?,
        rerank: RerankPolicy::default(),
    };
    let spec = SlotSpec::with_muvera(
        PredId::new(24),
        1,
        FieldFormat::MultiVector {
            token_dim: 128,
            metric: VectorMetric::InnerProduct,
        },
        config,
    )?;
    fs::write(out, spec.canonical_definition())?;
    Ok(())
}
