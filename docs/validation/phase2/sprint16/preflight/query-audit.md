# 授权域、图遍历与 SPARQL 开销复核

Sprint 16 阶段 0。归档测量对应 v0.3.1 `8f1efe0be15ce6672d6c325d45fa3e5b686abf43`，源文件行号相对 `crates/ontobase-<组件>/src/`。以下分开列出归档实测、按代码推算的操作数和待验证设计。没有用本机测量替代裸金属样本，也没有用多个独立 P50 相减分摊 CPU 时间。

## 1. 三个基线测量的是不同路径

| 归档 | 样本和统计口径 | 关键观察 |
|---|---|---|
| Stage 1 D2 | 每格预热 20 次，正式 100 次，9 个操作 × 3 个模式 × 4 档，成功 10,800/10,800 | 低权授权域每档混合 900 个样本，P50 约 132 ms。相同引擎重复打开会话，投影时还展开了与目标谓词无关的传递闭包证明 |
| Stage 2 原生检索 | 仅 Q001–Q240，各取 512 档一行，排除 P 系列 40 个正控 | 1,073.713 ms 中，逐题 `walk_ms / latency_ms` 的中位数为 96.396%。授权计时仅约 33 ms，图构建约 1,035 ms |
| Stage 1 C2-a | 同步 Python wheel，每种引擎、模式和查询独立进程，每格 100 次 | 静态全局点查 P50 32.779 ms，含整个 RDF 投影和解释装配，不能全部归给模式匹配 |

离线输入路径以 `OntoBase-paper-experiments/` 为根。SHA-256 对原始文件字节计算。

| 文件 | SHA-256 |
|---|---|
| `baremetal-stage1/d/src/read.rs` | `eb092d66e9f5d1cdf6425eada45eb2550dd2b93b9847402db02e710eb5add733` |
| `baremetal-stage1/results/suite-d/d2_overhead_proc.json` | `ee5cba7ec088409e022919e4c9eed20b892b54f4a98235e6b6f0fca4d93425fd` |
| `baremetal-stage1/results/suite-c/c2/summary.json` | `c4435e25b83047efe443c7fb39ce9cc6f555f5ba18688288e3d7b4dd93113a53` |
| `baremetal-stage2/repro/native/retrieval.jsonl` | `bcb17debbcef00e269c555e673d05c9218b11ce2cd364c2dde2ab45afbc0434e` |

## 2. D2 的常数开销与三节点环

`baremetal-stage1/d/src/read.rs:49–164,195–306` 的每个进程复用已经打开的 Embedded 和单线程 Tokio runtime，计时循环内按 T=42 建上下文和查询会话。120 个可见根包括两条 RDF knows、三条 follows 构成传递环、两条独立 sameAs、一个函数属性值和 112 个整数。额外 0、40、120、1,080 条都属于低权不可见整数。低权授权域 P50 依次为 132.291、132.359、132.085、132.083 ms，分别按同档九种操作的 `samples_ns` 合并后取最近秩。稳定延迟不等价于证明时序无侧信道。

| 0% 隐藏，低权，每格 100 次 | global P50 ms | authorized_domain P50 ms |
|---|---:|---:|
| Native 点查 / 两跳 | 0.379 / 0.386 | 131.891 / 131.755 |
| PGQ 点查 / 两跳 | 0.412 / 0.423 | 131.925 / 131.675 |
| GQL 点查 / 两跳 | 0.412 / 0.417 | 132.071 / 132.103 |
| SPARQL 点查 / 两跳 / CONSTRUCT | 169.210 / 168.554 / 169.282 | 161.137 / 161.180 / 160.901 |

### 从入口到重复工作

1. `cli-sdk/embedded.rs:629–700` 和 `query/session.rs:73–208` 把 Native、PGQ、GQL 的全局模式送往既有 pin_query 与图关系。授权域模式却先打开 RDF 会话，执行 `native_domain` 并构造 Domain。SPARQL 和 RDF 导出经 `cli-sdk/interop/read.rs:328–346,581–624` 也要求完整可见投影。全局 SPARQL 同样付出证明展开代价。
2. `query/session/rdf.rs:54–120,145–310` 检查受保护证据、快照与目录，过滤命名空间和标签，核验历史授权、端点存活、谱系、成员词项，按交集切片并扣减候选与字节预算。这里决定可见根，不能将未获权事实先塞入共享缓存。
3. `query/session/rdf.rs:343–432` 为输入快照计费、克隆根、选治理视图并投影。授权域走 `reasoner/session/query.rs:80–154` 的校验与 `Materialization::authorized`，再经 `reasoner/session/materialization.rs:212–263`、`reasoner/engine.rs:156–204,410–466` 重建源索引、分层闭包及冲突治理。全局 RDF 无约束时也调用授权根路径，有约束时固定全局物化，再叠加获权区间。D2 函数属性只有一个值，未形成需要互斥处理的竞争对，见 `reasoner/engine/conflicts.rs:212–270`。
4. `reasoner/session/query/rdf.rs:241–338` 在空谓词限制下遍历可见推导头，切时间片，按 `top_k = usize::MAX`、关闭精确概率的方式逐头解释。每条证明都要计分、合并信任和装配输出。仅缓存 `Arc<Materialization>` 仍会重复这一步。Native 授权域即使仅问 knows，也会处理 follows。SPARQL 还要再构造术语和断言。

### 可复核的证明规模

`reasoner/program.rs:136–155` 的传递规则是二元连接。`reasoner/engine/index.rs:8–11,184–190` 与 `engine/slice.rs:330–355` 区分显式、派生前提。`engine/explain.rs:34–155,178–220,374–471` 只在当前祖先链上拒绝重复的派生头，左右子树独立展开，显式根仍可选。下面用 Python 标准库复核单时间片的最终树数及叶出现次数。它不统计共享子树的实际分配字节。

```python
from functools import lru_cache
source = {(0, 1), (1, 2), (2, 0)}

@lru_cache(None)
def count(pair, ancestors):
    if pair in ancestors:
        return 0, 0
    x, y = pair
    trees = leaves = 0
    for i in range(3):
        left, right = (x, i), (i, y)
        a, p = count(left, ancestors | {pair})
        b, q = count(right, ancestors | {pair})
        a += left in source
        p += left in source
        b += right in source
        q += right in source
        trees += a * b
        leaves += a * q + b * p
    return trees, leaves

assert [count((0, i), frozenset()) for i in range(3)] == [
    (3276, 63198), (219, 2514), (400, 6440)]
```

三种起点轮换对称。九个 follows 派生头共有 **11,685** 棵最终证明树、**216,456** 次叶出现，另有 knows 链的一棵双叶证明。这里只计算公开子图的上述两种规则，不把中间展开、别名改写或源事实计作最终树。逐步计时未保存在 D2 归档中，不能给存储、权限、闭包、冲突和解释虚构各自耗时。二审应按这五段加编码与查询分段，分别测冷建、仅复用物化、连同投影复用和禁用缓存四组，并加入去掉 follows 环的等行数对照。

## 3. OntoBench 的热点在授权域邻接访问

`baremetal-stage2/repro/native/src/main.rs:372–475,476–560` 每题先打开历史会话、枚举并核对历史显式行，再打开点时刻会话。两次开会话及中间的核对同计入 `authorizations_ms`。随后对可见文档算余弦，从正分前八篇取两端，加真实锚点建图。PPR 明确使用 0.75。建图和排名复用于该题三个预算，不能视为三份独立样本。

| 512 档，240 题，最近秩 | P50 ms | P95 ms |
|---|---:|---:|
| 两次授权打开及历史回读 | 33.121 | 33.278 |
| 向量种子 | 1.278 | 1.370 |
| retrieve 建图 | 1,035.063 | 1,036.527 |
| PPR | 0.285 | 0.300 |
| 可见边核对和度数 | 1.428 | 1.443 |
| PCST | 2.417 | 2.952 |
| 每题总时间扣除以上六段的余项 | 0.119 | 0.125 |
| 每题总时间 | 1,073.713 | 1,075.664 |

`query/session/retrieval.rs:155–248,325–367` 每个入队节点处理一次，对 17 个显式边谓词分别探测出、入两个方向，其余谓词表为空。`query/session.rs:506–511` 转到 `query/session/governance.rs:117–145`，每次 Domain.scan 都完整遍历 stated，逐行调用 `limits.visit(1)`，只对命中行克隆和排序。`query/join/budget.rs:107–123` 含计时和原子计数。授权域此处没有直接利用物理 CSR 的常数时间偏移。

| 题数 | 节点 | 可见边 | 每题探测数 | 每题逐行检查 | 双向匹配数 |
|---:|---:|---:|---:|---:|---:|
| 220 | 956 | 1,092 | 32,504 | 35,494,368 | 2,184 |
| 20 | 936 | 1,072 | 31,824 | 34,115,328 | 2,144 |

按归档中的可见边等于图边、每行一条节点边、全部种子均在图内推算，240 题合计 **7,787,360** 次探测、**8,491,067,520** 次行检查、**523,360** 次双向匹配。下述复核只读 JSONL，在 Stage 2 目录运行。

```python
import json, math
from pathlib import Path
rows = [json.loads(x) for x in Path("repro/native/retrieval.jsonl").read_bytes().splitlines()]
rows = [r for r in rows if r["budget"] == 512 and r["id"].startswith("Q")]
assert len(rows) == len({r["id"] for r in rows}) == 240
d = [r["diagnostics"] for r in rows]
assert all(x["graph_edges"] == x["visible_edges"] for x in d)
assert sum(34*x["graph_nodes"]*x["visible_edges"] for x in d) == 8491067520
def pct(xs):
    xs = sorted(xs)
    return [xs[math.ceil(len(xs)*p)-1] for p in (.50, .95)]
for k in sorted(k for k in d[0] if k.endswith("_ms")):
    print(k, pct(x[k] for x in d))
print("remaining", pct(r["latency_ms"]-x["walk_ms"]-x["authorizations_ms"]
                       for r, x in zip(rows, d)))
```

逐题扣除授权与建图后的剩余时间 P50/P95 为 5.537/6.105 ms。达到端到端 10 ms 需要同时解决两段开销，还须控制大量空探测。这个差额是设计参考，不能承诺已实现的加速。尤其该驱动 `ReadOnly` 未覆写 `memory_access_domain`，按 `traits/security.rs:234–239` 必须禁用缓存。原驱动保留作无缓存组，温命中组须用另外明确提供稳定获权指纹及轮转保证的适配器，公开差异并逐题核对结果。

推荐在已授权 Domain 中按关系分别构造出、入邻接及每节点的非空谓词目录。保留 Graph 只接纳节点对象、Ontology 读 closure、方向、重复边、自环以及 `(subject, object, valid.start, handle.id)` 排序。按请求谓词原序读，跳过确定为空的探测时仍按同一逻辑预算扣费和检查取消。若沿用旧访问预算，批扣等价的可见行数并保持先后顺序及首个超限值，不能按隐藏行计费。变更计费口径须独立裁决。避免为每个空探测构造异步流。

## 4. C2-a 全投影和模式求值

语料有 10,000 条物理 RDF 三元组，2,080 条业务事实，720 组区间具象化。表中每格 100 次，单位 ms。两行的时刻和可见图不同，不能相除当作同条件优化收益。

| 场景 | 点查 P50 / P95 | 两跳 P50 / P95 | 路径 P50 / P95 |
|---|---:|---:|---:|
| 全局静态 T=6 | 32.779 / 32.945 | 32.585 / 32.818 | 32.939 / 33.110 |
| 授权域时态 T=10 | 27.595 / 27.735 | 27.960 / 28.140 | 27.797 / 27.919 |

独立完整导出耗时 77.211 ms，输出 20,160 条 N-Triples，包含另一套序列化和元数据，不能从查询时间中扣除。Stage 1 D2 的 50K 单次压力诊断中，45,000 条隐藏、特权全局 SPARQL 点查、两跳、CONSTRUCT 分别成功用时 2,173.025、2,178.235、2,164.922 ms。每格仅一次，不能反推 Windows 上的 10 秒超时已消失，也不能声称 50K 一定成功。

* `cli-sdk/interop/read.rs:328–433,581–624` 先读模型，`materialize(&BTreeSet::new())` 请求全投影，按全图建 Names、根引用和断言。每个推导证明还在线性查找 closure 中的匹配结论。随后复制词项并全图规范化空白节点。可按头 ID、SPO 和时间有序定位结论，保持旧逻辑遇到的第一个匹配。
* `cli-sdk/language/sparql/evaluate.rs:451–520` 按区间边界切片并在每个时刻重建 Triples。第 180、223、246、264 行附近的模式、序列、锚点存在性和逐层路径再扫描整张图。索引应在可见图上保留完整时态见证，按 SPO/POS/OSP 前缀检索，同前缀多命中恢复原 SPO 遍历顺序。全变量模式仍需线性枚举。复杂度 `O(log N + k)` 只针对单一索引区间，路径还受前沿大小、时间切片和证明合并约束。
* 零跳锚点存在性仍要覆盖任意谓词的入边和出边，避免自环双计。每层保留同终点全部见证与信任，逆向和逆谓词按异或决定方向。保持原 CONSTRUCT 对目标三元组再次核准并合并 WHERE 和目标的信任，OPTIONAL 仅按可见右行扣补区间，最终只合并答案和证明相同的相邻片。仅对能证明依赖完整的简单锚定模式下推，遇到无全局标签映射的空白项、未知规则依赖、冲突、别名或候选预算歧义即退回完整路径。
* 现有 `sparql_bounded_with_view` 已接收 ReasoningBudget，但 `interop/read.rs:619–624` 将 JoinOptions 默认 10 秒和请求时间取小再减已用时间，单改推理预算不能抬高上限。新增带选项的独立入口，旧入口仍走 10 秒默认规则。新入口在建图前固定单调绝对截止点，取调用者与宿主上限较小者，逐段传递剩余时间，不重置超时，不放宽候选、推导、深度与字节上限。超时仍以结构化失败结束。

## 5. 可缓存边界与验证条件

* 在实例内按租户和授权域隔离容量，分开保存不可变物化、可见行与邻接、RDF 术语图及其索引。不得持有可变请求预算、取消标记、查询会话或持久发布能力。预演写、沙盘、新增成员、错误、部分结果均不能填充正式缓存。
* `cli-sdk/embedded.rs:66–68` 的内置域值为固定策略标记。仅用这一值会错误共享。独立绑定主体验证身份、命名空间、规范有序完整标签、租户、分支身份和代际、提交、schema 和规则版本、点时刻或全历史、治理视图、读取一致性、插件实例及有效权限轮转令牌。变长字段带长度和类型，摘要命中后复核原始键。跨插件若无法证明令牌覆盖历史授权、节点、成员描述符和谱系，应绕过复用。None 不映射为空键，错误不得吞掉。
* 命中前重验当前权限与快照，轮转或旧请求构建期间撤权须禁止发布旧值。隐藏项不参加缓存准入、权重、逐出或预算决定。域内字节计数含被读者固定的旧 Arc、索引和构建中的预留，超容量走不缓存执行，禁止挤占其他域。Q5 在冷、热、驱逐、并发和轮转后同时核对字节、顺序、预算状态与错误。另用低预算重放高预算预热项，确保不能绕过完整逻辑计费。计时独立记录实际墙钟，不把命中状态或内存压力写入用户响应。
