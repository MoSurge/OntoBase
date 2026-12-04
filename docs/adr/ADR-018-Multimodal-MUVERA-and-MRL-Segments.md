# ADR-018 · OSEG v1 向量扩展修订 3 与多模型检索

**状态：Sprint 10 首次评审已批准。** 预检基线为 `f10a574`，实现分支从合并后的 `b4d1f4d` 创建。修订 3 的段布局、计分口径及发布阈值按本文和评测契约执行。[首审预检](../validation/phase1/sprint10/preflight/) · [评测契约](../validation/phase1/sprint10/preflight/benchmark-contract.md)

## 1. 哪些文件可以一起读

保留 OSEG 外层版本 1、64B 文件头、每项 64B 的按 kind 严格递增的目录、图的前十项，以及 `SegmentId = BLAKE3(node_count_be32 || contents)`。段属于单一租户；节点与跨段表的 31 位语义、已有两个 CSR 和全文段均沿用原契约。所有 `0x100..=0x1ff` 区块相对文件起点 64B 对齐，其他区块 8B 对齐。整数和浮点位模式均写大端。常规打开核对已固定的头部、目录摘要与布局；封段、外部导入及显式 verify 还校验每节摘要、全段内容地址、内部引用和发布见证。[ADR-009](ADR-009-Immutable-Segments-And-Metamodel.md) · [ADR-010](ADR-010-Compaction-And-Multimodal-Snapshots.md)

| 能力位 | 读取器选择 | 写入与降级 |
| --- | --- | --- |
| `0x03` | 原图路径，保留 Sprint 3 允许认证不透明扩展的行为。 | 图段按原格式封段。 |
| 基础位加 `0x04`，可带 `0x08` | 旧向量目录 `0x100..0x104`，描述符偏移 15 只接受修订 1 或 2。可检索快照还须核对 `0x105`。全文沿用 `0x180..0x183`。 | 原有 dense/SquaredL2/1–4 bit 写入继续使用修订 2。纯全文的 `0x0b` 也按原契约读写。 |
| `0x17` 或 `0x1f` | 新增 `0x10` 表示修订 3，必须与向量位 `0x04` 同时出现。该段所有向量槽采用 `0x110..0x116`，可共存原全文组。 | 只要段内含一种扩展槽，该段全部向量采用修订 3。旧读取器在头部拒绝未知能力位。 |

新读取器检查 `(caps & 3) == 3` 且 `(caps & !0x1f) == 0`。修订 3 的七节必须齐全，拒绝混入旧向量组、未定义的向量节、未知修订、标志或格式组合。已沿用的老段由老布局路径解释；扩展目录不能单独激活新语义。发布方在原子切换 Manifest 前校验可读能力，写入新格式前启用对应的存储格式门禁。回退部署须固定到所有引用均可由旧引擎读取的快照，并保留旧文件。重开、查询和升级读取器均不原地转写旧段。正常压实才按内容生成新 ID，固定的历史 Manifest 继续引用旧 ID。

**永久回归夹具。** `3546e78` 图段长 1,509B，ID 为 `2790c152c89639347e427b7c249db1ba02a6e232368ba4b9c985fbc991392f1d`，断言双向邻接、存活位、污点和 ID。`c993a8a-multifield.oseg` 长 2,912B，ID 为 `dd8dd10d4fd2bed2926af3b77d3cb406c0224af65b258c39caf67a86ba388775`。它包含谓词 12、模型 1 和 4 的修订 1 物理索引，须保持原邻接并对两个模型均得到行与平方距离 `[(4,0.25),(2,2.25)]`。独立物理夹具可验证和查询其索引；向外发布字段查询仍逐行要求授权见证。另测运行时生成的修订 2 双层路由、旧 witness 和新旧混合 Manifest。[图段夹具](../../crates/ontobase-segment/tests/fixtures/sprint3-3546e78-graph.md) · [双模型夹具断言](../../crates/ontobase-segment/src/vector/compatibility.rs)

## 2. 修订 3 的磁盘契约

下表中的偏移以字节计，从 0 开始。区块内每个槽单独从 64B 边界起始，按槽顺序紧排，所需填充均为零。标量使用显式映射，保留位必须为零。目录 count 的定义也参与验证。

| kind | count | 载荷 |
| --- | --- | --- |
| `0x110` | 槽数 N | 64B 前导后紧跟 N 个 192B 描述符。前导偏移 0 的 4B 为 ASCII `VEC3`，4 为 u16 修订 3，6 为 u16 描述符宽 192，8 为 u32 槽数，其余为零。 |
| `0x111` | 总字段行数 | 每行 64B，槽内按 `(LocalOrdinal, valid_start)` 严格递增。 |
| `0x112` | 总字段行数 | Dense/Multi 的 Extended RaBitQ 位面，Binary 的切片长度为零。每个码按位从低到高写平面，平面内连续 8 个坐标从低位到高位。 |
| `0x113` | 总字段行数 | Dense/Multi 每行 16 个大端 u32 槽内邻居，后接 ADR-010 修订 2 的双层路由，中心为 64B、偏移与行号均为 u32。参数修订 2 的 Multi 槽还可带下述微桶尾部。Binary 切片长度为零。 |
| `0x114` | 总字段行数 | 精排原始数据。Dense 为完整维度 f32，Multi 为按输入顺序排列的 token/patch × 原始维度 f32，Binary 为 u64 字数组。变长行按 64B 对齐。 |
| `0x115` | 总字段行数 | 每行一份可独立定界的事实见证。载荷为已有显式事实线编码（含 subject/predicate、FactId、双时态记录、namespace、策略、TrustTier）加 model_id:u32、modality:u8、witness_metric:u8 与 32B 槽定义摘要。只接受该行的插入见证。 |
| `0x116` | 槽数 N | Dense 与 Binary 切片为空。Multi 的 64B 参数头在偏移 0、4、8、12 存 `R, h, p, revision` 四个大端 u32，偏移 16 存 u64 seed。修订 1 的偏移 24–63 为零。修订 2 在 24、28、32 依次存候选策略的最小数、千分比、最大数（u32），36–63 为零。随后依次存 R 组 `h×D` 个 f32 SimHash 平面与 R 组 `p×D` 个 f32 投影系数，行优先。策略和实际系数共同参与槽定义摘要。旧定义按原字节解释，重开、分支与压实沿用已注册槽的定义。 |

微桶尾部沿用 `0x113`，从下一个 64B 边界起写。64B 头的前 8B 为 `4D 56 52 54 00 00 00 01`，随后四个大端 u32 为行数、补齐后的 FDE 维度、每桶最多 48 行、桶数，其余字节为零。每桶在 64B 记录头中写原 postings 的起点和长度（u32）及带符号均值码的缩放因子（f64），其余字节为零；头后每维一个 i8，取值 −127 至 127。均值取自该桶经校正的旋转 4-bit 文档码。每次质心打分与每个文档码打分均计入 8,192 次上限，读取 postings 或邻接均计入 65,536 次上限。读者仍接受没有尾部的旧段。

每个描述符偏移 0、4 为 `PredId:u32`、`model_id:u32`，8–11 四个 u8 依次为 modality、OSEG metric、bit_width、flags。12、16、20 分别为 u32 的 `raw_dim`、`index_dim`、`row_count`；24 为 `rotation_seed:u64`。32–63 为 BLAKE3 槽定义摘要，其输入依序为描述符字节 `[0,20)`、`[24,32)` 和该槽的完整 `0x116` 参数字节。64–159 为六对大端 `(offset:u64,length:u64)`，顺序对应 `0x111..0x116`，offset 相对**各自区块**起点。160–191 保留为零。槽按 `(PredId,model_id,modality)` 唯一排序。空切片记录当前槽的对齐偏移及零长度。flags 仅 bit 0 表示模型声明并启用了 MRL 前缀。

字段行偏移 0 为 ordinal:u32，4–7 为零，8 为 valid_start:i64，16 与 24 为粗排向量平方范数和 RaBitQ 校正因子 f64。32 为相对本槽 raw 切片的字节偏移 u64，40 为 item_count:u32，44–47 为零，48 为相对本槽 witness 切片的偏移 u64，56 为该见证长度 u32，60–63 为零。Dense 与 Binary 的 item_count 均为 1；Multi 的非空集合按该计数求原始字节长度。Binary 的范数、因子、旋转种子和位宽均编码为零，`raw_dim=index_dim` 是有效比特数。验证时检查节点序号、见证绑定、区间、所有 count/offset/乘法的溢出、子切片不重叠且完全覆盖、度量相容性、有限 f32/f64、导航行号和填充。先核对大小及请求资源上限，再分配、映射或评分。

| 类型 | OSEG 修订 3 | 热层 witness |
| --- | --- | --- |
| modality | Dense=1、MultiVector=3、Binary=4；Text=2 仅在全文路径使用 | Dense=1、Text=2、MultiVector=3、Binary=4 |
| metric | SquaredL2=1、Cosine=2、InnerProduct=3、Hamming=4、Tanimoto=5 | SquaredL2=0、Cosine=1、InnerProduct=2、Hamming=3、Tanimoto=4 |

新编码使用逐标签匹配。旧 witness 的 Dense/SquaredL2 字节仍为 `01 … 00`，旧 OSEG 的对应 metric 仍为 1。未知枚举值、未知 flags、不兼容的维度/位宽和槽组合返回结构化错误。[版本化媒体契约](../../crates/ontobase-traits/src/media/media_v2.rs)

## 3. 热层、见证与授权

本地现有规格键 `scope[10] || 'F' || pred_be32 || model_be32` 的 6B 值为 `dim_be32 || bit_width || 1`。新读取器只将其映射到原有 Dense/SquaredL2。新注册键为 `scope || 'G' || pred_be32 || model_be32 || modality:u8`，值 `version:u8=1 || definition_hash[32] || canonical_definition`，末项为生成该摘要的完整输入字节。即使库中只有 L0，恢复也能重现槽参数和实际投影矩阵。在持有分支写入权的同一事务内核对新旧定义、批内重复、预期头，按需补充新规格，随媒体值、证据和 Manifest 原子发布。兼容写保留原 `F` 值；非 Dense 不与旧 `F` 定义相撞。同一槽变更模型定义使用新模型 ID。分支 fork 复制本分支两类定义，重启、崩溃、混合定义、同批异参及跨分支冲突均需对拍。[当前注册及 WAL 布局](../../crates/ontobase-storage-local/src/journal.rs)

新媒体 WAL 帧以独立的版本 2 编码；现有版本 1 的节点事件和字段见证继续原样解析。v2 先存 u32 节点数及原节点记录，再存 u32 字段数，每个字段为 u32 长度界定的版本化见证与操作/载荷。输入、模型定义、预算与源证据在条件写内验证。第一次发布扩展媒体时，在同一持久批中把本地 `settings["format-pos"]` 值的首字节由 1 提升至 2，原有已排序的 4B POS 谓词序列保持原值。v0.1 启动时已逐字节检查该强制键，从而会在接收任何业务请求前拒绝打开新库。新读取器显式识别两版并继续核对 POS 配置；回退旧部署使用升级前的一致备份。查询、MCP 与 SDK 从注入的插件读取能力，继续支持旧插件的默认拒绝契约。[旧库配置检查](../../crates/ontobase-storage-local/src/lib.rs) · [ADR-017](ADR-017-Plugin-Evolution-and-Extraction-Gate.md)

热层及遮蔽键由租户、分支身份、subject、4B PredId、model_id、modality、valid_start 构成；快照另固定源提交、schema、业务时刻/区间与调用者。更新某模型、字段撤回和区间缩短只遮蔽相同版本的段行。L0 替换、独立来源、节点/Passage 存活、业务时间、证据及授权求交均在候选计分、排序及 RRF 前生效。精排绑定获权的原始行、FactId 与污点；稳定并列按全局身份和事实版本决胜，跨段不比较 ordinal。每条 RRF 列表显式指定模型、模态、度量及定义，以同一快照的合法实体合并。裸索引、导航邻居和未授权命中数仅在受信执行器内可见。

公共 MCP 的 `onto_ground_entities` 和 RRF 沿用 `grounded_vectors` 对获权原始值计分的安全语义。只有执行器能证明拓扑、入口、训练码本、统计量及裁剪边界均只依赖同一可见语料时，才可走 ANN。其余请求在预算内对获权集确定性计分；预算耗尽返回结构化预算错误。业务过滤的速度测试使用全权语料与独立的业务掩码。权限非干扰另以两个仅在隐藏、撤回、过期媒体上有差异的库逐项比较公开候选、排序、分数、解释和决策，另覆盖同一节点其他模型继续可见、旧快照保留和断电重开。[当前确定性 grounding](../../crates/ontobase-segment/src/search.rs)

## 4. 计分口径

量化零范数的原向量或 FDE 时，记录零平方范数、零校正因子和确定的码字。查询范数或该行因子为零时，估算内积为零。两端全零的平方距离为零，一端全零时平方距离为另一端的平方范数。原始 token 的 MaxSim 精排仍按原 token 计算，零 FDE 仅决定粗排贡献。零分与其他并列分数按同一稳定身份顺序裁决。Cosine 在写入和查询时都检查全维与启用的 MRL 前缀，零范数返回结构化错误。覆盖 L0、已封段、标量与 SIMD 四条路径。

- **Dense、MRL 与 Extended RaBitQ。** Dense 接受有限 f32，原始与索引维度均在 1–65,536。普通模型用全维；MRL 只对目录明确声明的模型使用前缀，对 `index_dim ≤ raw_dim` 的粗排结果读取完整 f32 精排。Cosine 分别按当前粗排前缀和完整维度求模，写入/查询拒绝对应零范数；IP 保留模长，SquaredL2 允许零向量。粗排对索引向量应用有种子的符号 Hadamard 旋转和补零，平面宽为 `max(8,next_power_of_two(index_dim))/8` 字节，每行 1–9 个平面。9-bit 标量码使用至少 u16，码字平方和和加权点积使用至少 i64。在最大维度和 9-bit 边界逐值对拍标量与运行时选取的 SIMD 分支。[Extended RaBitQ](https://arxiv.org/abs/2409.09913) · [Matryoshka Representation Learning](https://arxiv.org/abs/2205.13147)
- **度量一致性。** 将现有估算器分解为校正后的内积估计 `ip`。SquaredL2 以 `||q||²+||x||²−2ip` 升序，IP 以 `ip` 降序，Cosine 以归一化点积降序。槽内建图、路由分桶的查询排序、ACORN-1 束和精排采用对应槽的排序方向。MUVERA FDE 用原生最大内积，经量化的 FDE 仍保存范数与因子；比较两个不同模长、L2/Cosine/IP 排序互相矛盾的 FDE 作为回归。沿用既有搜索预算、极窄掩码顺扫、ACORN-1 和掩码游走的选择率门槛。新粗排分数仅用于提名，返回原始度量的精排值。
- **MUVERA。** Multi 槽保存原模型 token/patch 的有限 f32，集合非空，查询和文档均受 token 数与字节预算约束。token 度量允许 Cosine（逐 token 单位化、拒绝零范数）或 InnerProduct（保留原值）。每次重复共享相同的 SimHash 超平面和 `±1/√p` 线性投影；符号判定位为 `dot>0`，平面 j 对应桶号第 j 个低位。查询桶累加各 token，空桶为零；文档非空桶取均值。文档空桶选取 SimHash 位串与该桶 Hamming 距离最小的一个原 token/patch，复制该元素的投影，同距取最小原始序号。例如文档只有一个非空桶，其中两个元素沿某投影轴的值依次为 2 和 4，则该轴在非空桶为 3，在空桶为 2。按重复、桶号、投影坐标顺序拼接，FDE 维数为 `R × 2^h × p`，范围 1–65,536。保存的系数是读端规范，生成种子用于复现。FDE 不做整向量归一化。精排定义为 `MaxSim(Q,D)=Σq max_d dot(q,d)`；定向平均 Chamfer 为该值除以查询 token 数，保持同查询排序。只访问已获权候选的完整原始 token 或 patch。[MUVERA 原论文](https://arxiv.org/abs/2405.19504) · [作者实现中的空桶补全](https://github.com/google/graph-mining/blob/main/sketching/point_cloud/fixed_dimensional_encoding.cc#L252-L270)
- **Binary。** `raw_dim` 是有效位数，范围 1–65,536；以大端 u64 字数组保存，逻辑位 i 为第 `i/64` 个字的第 `i%64` 个低位，末字未用高位必须为零。Hamming 以 XOR 的 popcount 升序；Tanimoto 以交集 popcount 除以并集 popcount 降序，两个全零向量相似度为 1，只有一侧全零时为 0。首版在获权掩码上按预算精确顺扫，分数对拍独立逐位实现，覆盖 1、63、64、65 位、空交、空并及尾部填充。

## 5. 第 19–20 周验收

第 19 周按格式矩阵先完成读写、损坏与历史夹具测试，再实现热层/WAL 镜像、1–9 位计分、指标和多模型键验证。第 20 周接入 MUVERA、MRL、Binary、混合候选与精排，检查内存峰值、逐槽压实、跨模态 MVCC 以及六插件注入。实现沿用当前审计过的 Rust 依赖与 SIMD 封装。首次评审记录了依赖指纹、旧段对照与独立真值探针；第二次评审按相同口径复跑。

第 20 周评审用事先固定的语料、过滤掩码、预算和独立全量真值报告 Recall@10/P95/内存，并复跑 v0.1 百万稠密向量及并发零幽灵门禁。首轮 `a5f1b0c` 的 MUVERA 配置为 R=16、h=4、p=16、seed=42，ColBERT 模型输出已经逐 token 归一化，冻结为 f32 并以 InnerProduct 槽保留精确输入。MRL 报告 768 全维与 256/512 两种前缀。候选耗尽、退化扫描、低召回及基准超预算均保留在结果中。规模、阈值、重跑规则和对照组以[首审评测契约](../validation/phase1/sprint10/preflight/benchmark-contract.md)为准。

### 公共获权读视图与预算

客户端以谓词、目录模型名和模态绑定槽。宿主从固定 schema 解析物理模型、度量与前缀，逐槽裁剪当前事实、证明和获权类型证据，再按实体汇合热字段与段字段。小候选集、二值和历史读取可使用获权原始值确定性精排。大候选集在受权行上用与持久槽相同的投影和量化码提名，精排在获权实体间应用槽内候选策略，MRL 和旧 MUVERA 定义的上限为 128。同一实体在每个排名里投一票。热字段编码和查询准备扣减同次调用的共享预算。行为上下文绑定参与排名的获权字段见证并保留来源污点。 推导媒体的归属由固定快照中的 `(FactId, S, P, O)` 和该时刻的获权证明共同确定。所有候选共享访问、内存与时间预算；返回证明时校验结论、叶子租户与时间片。

全权语料带业务过滤掩码的物理 ANN 使用分层导航与有界二跳搜索。公开请求还须验证类型、权限和推导前提，逐项计分的范围由获权视图确定。两条路径的工作量与时间分开报告。[MCP 协议用例](../../crates/ontobase-cli-sdk/tests/mcp_contract/vector_slots.rs) · [冻结的验收契约](../validation/phase1/sprint10/preflight/benchmark-contract.md)

### 初次盲测（`a5f1b0c`）

原始 f32 精排只读取前 128 个候选。正式测量中，SQuAD 在 5% / 25% / 100% 的 Recall@10 为 0.93281 / 0.88125 / 0.81328；合成库全可见时为 0.85391。校准对拍显示，即使对全库逐行计算未量化 FDE 的内积，前 128 项仍会漏掉原始 MaxSim 的 Top-10。高速导航与精确重排均受提名阶段的召回影响。该次测量的布局、投影、样本划分、候选上限与 0.95 门槛均已归档。本轮评测作为该配置的实测能力边界留档。[完整判定与操作数](../validation/phase1/sprint10/release/retrieval/README.md) · [候选分解](../validation/phase1/sprint10/release/calibration/README.md)


### 校准后冻结的新槽默认值

新建 MUVERA 槽使用 R=16、h=4、p=32、seed=42，维度为 8,192，码宽为 4 bit。对 SQuAD 的 500 篇可见文档，原值 FDE 要覆盖 309/320 项真值，R16/h5/p16 至少需要 C=214，而 R16/h4/p32 需要 C=140。两套数据按相同策略取 `min(V,clamp(ceil(170×V/1000),172,1536))`；请求预算可进一步降低上限。MRL 沿用原固定候选策略。

SQuAD 全可见档在相同新几何、C=1,536 下，原导航命中 299/320，全量 4-bit 码穷举命中 318/320。部分高分行所属的桶缺少获选入口，增加精排数仍会遗漏这些行。用 64d 原型引导 512d 分区的试验降到 285/320。获准语料上的最终导航按全维微桶均值排序，逐桶提名并留出预算访问图邻接，在同一估分上限内取得 313/320。合成全可见档为 316/320。[按查询的导航对照](../validation/phase1/sprint10/retune/calibration/05-micro-r16-h4-p32-ceilings-real/candidate-ceilings.json) · [固定发布操作点](../validation/phase1/sprint10/preflight/benchmark-contract.md)
