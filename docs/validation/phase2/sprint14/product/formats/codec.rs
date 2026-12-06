//! Reproduce the exact public codecs compiled from the candidate tree.
use ontobase_rdf_component_probe::rdf::{Format, parse, profile, serialize};
use std::{env, error::Error, fs, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [format, source, base, output] = args.as_slice() else {
        return Err("usage: codec FORMAT SOURCE BASE OUTPUT_DIRECTORY".into());
    };
    let input = fs::read(source)?;
    let statements = parse(format.parse()?, &input, Some(base))?;
    let assertions = profile::decode(&statements)?;
    let graph = profile::encode(&assertions)?;
    fs::create_dir_all(output)?;
    for (fmt, ext) in [(Format::NTriples, "nt"), (Format::Turtle, "ttl"), (Format::JsonLd, "jsonld")] {
        fs::write(Path::new(output).join(format!("out.{ext}")), serialize(fmt, &graph)?)?;
    }
    println!("statements={} assertions={} graph={}", statements.len(), assertions.len(), graph.len());
    Ok(())
}
