# ADR-004：纯 Rust 向量检索内核与 AI-Native 读写上下文闭环

- **状态**：已采纳（Accepted）
- **决策日期**：2026-11-22
- **关联文档**：[03-Vector-and-Neuro-Symbolic-Search.md](../architecture/03-Vector-and-Neuro-Symbolic-Search.md)、[04-TimeSeries-and-Temporal-Ontology.md](../architecture/04-TimeSeries-and-Temporal-Ontology.md)、[06-Ontology-Evolution-Federation-and-Agent-API.md](../architecture/06-Ontology-Evolution-Federation-and-Agent-API.md)

## 背景（Context）
1. 早期选型使用 C++ `usearch` 作为 L0 内存图库，但其 FFI 黑盒仅支持简单单跳 filter 回调，无法织入 **ACORN-1** 二跳穿透逻辑；且 1-bit RaBitQ 在高过滤率下会放大 NVMe 精排候选集 IOPS；
2. 早期方案重“读”轻“写”，缺乏非结构化文档自动抽取入本体的闭环，且 `onto_expand_context` 缺乏面向硬 Token 预算的 SOTA 子图算法与双时态 Agent 记忆模型。

## 决策（Decision）
1. **放弃 `usearch` 黑盒，构建纯 Rust 向量与多模态内核**：
   - 将 **Extended RaBitQ（1–9 bit 自适应，推荐 2/4-bit）** 与 **ACORN-1** 谓词穿透原位织入纯 Rust 不可变段导航图；
   - 引入 Google **MUVERA（FDE）** 将多向量（ColBERT / ColPali 多模态 PDF）统一至同一套过滤向量索引；
   - 原生支持 **MRL 变长前缀截断** 与 **Multi-Model Embedding 版本共存**（商业版配零停机灰度 Re-embedding）。
2. **AI-Native 写入与记忆闭环**：
   - `TBox + SHACL (CBox)` 编译导出 EBNF / JSON Schema，对接 **XGrammar / LLGuidance** 受限解码抽取；
   - 原生内置 **Zep/Graphiti 风格三层双时态 Agent 记忆**（情景/语义/程序 + 自动失效旧区间 + 后台巩固 + 活数据衰减）。
3. **SOTA 预算受限子图上下文原语**：
   - 在 `mmap CSR + L0 Delta Overlay` 上内置 **HippoRAG 2（Personalized PageRank）** 与 **G-Retriever（Prize-Collecting Steiner Tree, PCST）**，在严格 Token 预算上限内输出全局关联度最高、连通且带证明树的语义子图。
4. **查询语言收敛**：首期聚焦 **SQL:2023 PGQ / ISO GQL + Native MCP**，Phase 2 补齐 `SPARQL 1.2`，将 `BoxEmbedding` 与 `GraphQL` 移入远期规划。
