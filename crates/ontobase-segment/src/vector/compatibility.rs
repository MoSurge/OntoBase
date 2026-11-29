use super::*;
use crate::{content_id, verify};
use ontobase_traits::{RoaringBitmap, UnifiedSegment};

/// Produced by the encoder at c993a8a. The two revision-1 fields share a
/// predicate but have different models, bit widths and navigation offsets.
#[test]
fn open_and_query_original_fixed_degree_multifield_segment() {
    let contents = Bytes::from_static(include_bytes!("fixtures/c993a8a-multifield.oseg"));
    let id = content_id(6, &contents);
    assert_eq!(
        blake3::Hash::from_bytes(id.0).to_hex().as_str(),
        "dd8dd10d4fd2bed2926af3b77d3cb406c0224af65b258c39caf67a86ba388775"
    );
    let segment = UnifiedSegment {
        id,
        node_count: 6,
        contents,
    };
    verify(&segment).unwrap();
    let reader = SegmentReader::open(&segment).unwrap();
    let index = VectorIndex::open(&reader).unwrap().unwrap();
    index.validate().unwrap();
    let mask = RoaringBitmap::from_iter([0, 2, 4, 5]);
    for bits in [1, 4] {
        let field = index.field(PredId::new(12), u32::from(bits)).unwrap();
        assert_eq!(field.spec.bit_width, bits);
        let old_links = if bits == 1 {
            [5, 1, 2, 4]
        } else {
            [1, 2, 3, 5]
        };
        assert_eq!(field.neighbors(0).collect::<Vec<_>>(), old_links.repeat(4));
        assert_eq!(
            field.identity(4).unwrap(),
            (LocalOrdinal(4), TimestampNs(-11))
        );
        let result = field
            .search(&[3.5, 0.25, -0.5, 1.0], &mask, 2, SearchBudget::default())
            .unwrap();
        assert_eq!(result.hits, [(4, 0.25), (2, 2.25)]);
    }
}
