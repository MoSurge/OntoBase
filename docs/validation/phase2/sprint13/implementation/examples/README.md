# Offline Agent examples

A fresh Windows x64 CPython 3.13.2 environment outside the source tree installed the wheel from commit `1952a6ef282af802f2958d77f31407019adf0301`. All four examples ran against that revision's release CLI and Rust 1.90.0 reviewer and exited 0. The wheel SHA-256 was `a53dde0701b03741fc90c403c8e5b0c31faebb2577dc3f25d4ef21c59feec687`. The results also record hashes for the CLI, installed native module and reviewer, plus per-example durations and assertions. [Transcript](windows-offline.txt) · [Results](windows-offline.json)

| Example | Observed result |
| --- | --- |
| MCP clients | Both generated configurations negotiated 2025-11-25, discovered the four released wire names, read LLGuidance grammar, expanded an 830-token context and returned `hitl_approval_required`. Invalid HTTP bearer authentication returned 401. |
| Constrained extraction | Seven invalid candidates rejected, zero illegal commits after reopen. Hidden matching and nonmatching identities gave identical public receipts. The trusted reviewer observed zero guest calls and zero action commits before approval, one each after idempotent replay. |
| Maintenance memory | 156 samples yielded enter at 60 and recover at 114. A 60 ns gap with a 4 ns limit preserved the checkpoint. Six time-travel reads and the three-table lake matched after standalone bundle recovery. A separate namespace recalled zero memories. |
| Framework loop | A single decision carried untrusted evidence through grounding and expansion to mandatory approval. Independent operator replay committed once. The installed extension permitted a concurrent writer; both durable cancellation boundaries passed. |

GUI handshakes with a particular Claude Desktop or Cursor build, remote model inference, and credentialed Agents SDK runs require their respective clients or endpoints. The runbooks distinguish those executions from the local subprocess protocol tests. [English runbook](../../../../../../examples/README.md) · [中文运行指南](../../../../../../examples/README.zh-CN.md)
