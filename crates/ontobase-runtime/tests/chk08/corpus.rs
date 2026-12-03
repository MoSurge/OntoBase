//! Release and CI share the same case IDs, raw inputs, and schema.
use ontobase_metamodel::{CompiledOntology, OntologyDefinition, extraction::GrammarFormat};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const PAPER: u64 = (1 << 56) | (7 << 40) | 1;
const ENTITY_PREFIX: u64 = (2 << 56) | (7 << 40);

pub struct Case {
    pub id: String,
    pub target_class: u64,
    pub document: String,
    pub category: &'static str,
}

pub fn definition() -> OntologyDefinition {
    OntologyDefinition::from_bytes(include_bytes!("ontology.json")).unwrap()
}

pub fn positive(identity: &str) -> String {
    serde_json::json!({"identity": [identity]}).to_string()
}

pub fn cases() -> Vec<Case> {
    let mut cases = Vec::with_capacity(1000);
    for (group, category) in [
        "unknown_class",
        "predicate_domain",
        "scalar_type",
        "numeric_range",
        "enum_pattern",
        "duplicate_cardinality",
        "graph_shape",
        "source_version",
        "authorization",
        "taint_mixed",
    ]
    .into_iter()
    .enumerate()
    {
        for sample in 0..100 {
            // Permute the counter with a fixed seed; every group still contains
            // 100 distinct identities and both variants have 50 witnesses.
            let n = (sample * 37 + 42) % 100;
            let identity = format!("case-{group}-{n:03}");
            let key = format!(r#""identity":["{identity}"]"#);
            let mut target_class = PAPER;
            let document = match group {
                0 => {
                    target_class = PAPER + 1000 + n;
                    positive(&identity)
                }
                1 if n % 2 == 0 => format!(r#"{{"alien{n}":[1],{key}}}"#),
                1 => format!(r#"{{"body":["passage only"],{key}}}"#),
                2 if n % 2 == 0 => format!(r#"{{{key},"rank":["{n}"]}}"#),
                2 => format!(r#"{{{key},"title":[{n}]}}"#),
                3 if n % 2 == 0 => format!(
                    r#"{{{key},"rank":[{}]}}"#,
                    i128::from(i64::MAX) + 1 + i128::from(n)
                ),
                3 => format!(r#"{{"amount":["1{:038}"],{key}}}"#, n),
                4 if n % 2 == 0 => format!(r#"{{{key},"status":["status-{n}"]}}"#),
                4 => format!(r#"{{"code":["lower{n}"],{key}}}"#),
                5 if n % 3 == 0 => format!(r#"{{{key},"\u0069dentity":["other"]}}"#),
                5 if n % 3 == 1 => format!(r#"{{{key},"rank":[{n},{n}]}}"#),
                5 => format!(r#"{{"identity":["{identity}","extra"]}}"#),
                6 => format!(
                    r#"{{{key},"peer":["{:016x}"]}}"#,
                    ENTITY_PREFIX | (9000 + n)
                ),
                7 | 8 => positive(&identity),
                9 if n % 2 == 0 => format!(r#"{{{key},"trust":["System"]}}"#),
                9 => format!(r#"{{{key},"title":["valid text",{n}]}}"#),
                _ => unreachable!(),
            };
            cases.push(Case {
                id: format!("chk08-{:02}-{sample:03}", group + 1),
                target_class,
                document,
                category,
            });
        }
    }
    cases
}

/// Missing classes are rejected by the format selector before the official
/// matcher runs. Both classes of rejection are counted separately in the log.
pub fn official_results(model: &CompiledOntology, cases: &[Case]) -> BTreeMap<String, bool> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/validation/phase1/sprint9/chk08_matcher.py");
    let mut child =
        Command::new(std::env::var_os("ONTOBASE_LLG_PYTHON").unwrap_or_else(|| "python".into()))
            .arg("-I")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
    let mut input = child.stdin.take().unwrap();
    let grammar = model
        .export_extraction_grammar(&[PAPER], GrammarFormat::LLGuidance)
        .unwrap();
    // Length-prefix the unmodified UTF-8 grammar; case documents use one
    // compact line each (including the deliberately duplicate JSON keys).
    writeln!(input, "{}", grammar.len()).unwrap();
    input.write_all(grammar.as_bytes()).unwrap();
    let mut results = BTreeMap::new();
    for case in cases {
        if case.target_class == PAPER {
            writeln!(input, "{}\t{}", case.id, case.document).unwrap();
        } else {
            assert!(
                model
                    .export_extraction_grammar(&[case.target_class], GrammarFormat::LLGuidance)
                    .is_err()
            );
            results.insert(case.id.clone(), false);
        }
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "official matcher failed: {}",
        output.status
    );
    let selected = results.len();
    for line in std::str::from_utf8(&output.stdout).unwrap().lines() {
        let (id, status) = line.split_once('\t').unwrap();
        assert!(
            results
                .insert(id.to_owned(), status.parse().unwrap())
                .is_none()
        );
    }
    assert!(cases.iter().all(|c| results.contains_key(&c.id)));
    assert_eq!(results.len(), cases.len());
    eprintln!(
        "CHK-08 grammar: selector_rejections={selected} matcher_masked={} matcher_accepted_through_eos={}",
        results.values().filter(|v| !**v).count() - selected,
        results.values().filter(|v| **v).count()
    );
    results
}
