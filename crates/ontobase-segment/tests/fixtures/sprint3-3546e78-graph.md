# OSEG v1 graph compatibility fixture

`sprint3-3546e78-graph.oseg` contains the exact bytes produced by the encoder at commit `3546e783abb0299a810cde815e7dcb4780d9f701`. The fixture is the first sealed segment in the historical unit test `tests::deterministic_bidirectional_csr_preserves_order_degree_and_full_edge_metadata` in `crates/ontobase-segment/src/tests.rs`. The archived test wrote its `seg.contents` to disk, then ran its original reader and metadata assertions. The encoder and its dependency lockfile came from that commit.

| Field | Expected |
| --- | --- |
| File length | 1,509 bytes |
| BLAKE3 of file | `1e236442bcf65fc58911b70219eb101cad27547d92b9e153dbd02caf6dcf90d0` |
| SegmentId, BLAKE3 of node count as BE u32 followed by file bytes | `2790c152c89639347e427b7c249db1ba02a6e232368ba4b9c985fbc991392f1d` |
| Header | OSEG v1, 10 sections, 2 local nodes, capabilities `0x03`, tenant 7 |
| Local entities | Routing prefix 11, sequence 1 at ordinal 0 alive, sequence 2 at ordinal 1 dead |
| External entities | Routing prefix 11, sequences 73 and 99 |
| CSR order | Outgoing ordinal 0 has FactId sequences 3, 4, 2, 1. Incoming ordinal 1 has sequences 6, 4, 2, 5. |
| Fact metadata | All six facts are inferred with external untrusted taint, namespace 审计, tags regulated and 异常, confidence bits `0x3800` and PropsRef `u64::MAX`. |
