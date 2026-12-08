# Sprint 14 · 可移植 RDF 与只读查询文法提案

评审基线 `8dc0cbf`。本文规定首审推荐的实现边界和二审测试输入。三种 RDF 文档描述同一默认图。多时间片和来源使用 [ADR-022](../../../../adr/ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) 的具象化词汇。扩大可接受的文法须另行评审。本提案不声明 SPARQL 1.2 全规范符合性。

## 1. 依据与依赖选择

NT 和 Turtle 使用 W3C 2014 Recommendation 的词法。JSON-LD 使用 2020 Recommendation 的本地、平面默认图子集。SPARQL 对齐 2026-12-01 Working Draft 的只读语法与代数。该稿的 `PathMod` 只有 `?`、`*`、`+`。本文的逆路径和序列属于 W3C 语法。计数重复 `{m,n}` 是 OntoBase 方言扩展。对通用标准读者输出的三种文件仅使用其各自的标准编码。[N-Triples](https://www.w3.org/TR/n-triples/#grammar-production) · [Turtle](https://www.w3.org/TR/turtle/#sec-grammar) · [JSON-LD 1.1](https://www.w3.org/TR/json-ld11/) · [JSON-LD 算法](https://www.w3.org/TR/json-ld11-api/) · [SPARQL 1.2 固定版本](https://www.w3.org/TR/2026/WD-sparql12-query-20261201/#sparqlGrammar)

| 路线 | 工程取舍及评审门槛 |
| --- | --- |
| A · 安全 Rust 小型词法分析器、递归下降与既有执行器（推荐） | 复用已锁定的 `serde_json`、`regex`、原生值编解码与宿主。保留按源文本位置诊断、按请求收费、导入全量预验证和只读会话。需要自行维护 Unicode 转义、前缀与 BASE 处理、词形与值区分、重复 JSON 键检测、时间分片和负例。按下述文法限制维护面。 |
| B · 外部 RDF/SPARQL 解析 crate | 可扩大语法覆盖并减少手写词法，但仍需自行绑定 OntoBase 授权、有效区间、预算和具象化语义。额外的 AST 或 store 不能直接执行用户查询。首审未选择或添加任何外部 RDF/SPARQL crate，也没有针对它们的编译或许可实测。若改选，先提交精确版本、最小 features、依赖树增量、Windows MSVC / manylinux_2_28 + Rust 1.90.0 及双平台严格 deny 原始探针，再决定产品依赖。 |

本次仅设计。业务阶段允许在既有 crate 内使用工作区已经解析的库。当前 CLI 已直接依赖 `serde_json`，`regex 1.13.2` 已经由元模型引入。CLI 新增对它的直接边也须在二审按目标平台对比 `cargo tree -e features`、锁文件和注册表包清单。目标是新增注册表包 0、维持 421 个，保留现行 `deny.toml`。独立 Python 读者仅为验收工具。

## 2. 数据格式

以下 EBNF 的引号表示终结符，`[]` 表示可选，`{}` 表示零到多次。大写词法名按所引 W3C 产生式匹配。除注明外按最长合法词法匹配，输入必须消费到 EOF。RDF 文档均为严格 UTF-8。前缀、变量、IRI、字符串及 `a` 区分大小写，SPARQL 关键字不区分 ASCII 大小写。

```ebnf
NT          = { NTLine EOL } [ NTLine ] EOF ;
NTLine      = [ (ABSIri | BNode) ABSIri NTObj "." ] [ Comment ] ;
NTObj       = ABSIri | BNode | DQString [ "^^" ABSIri ] ;
TTL         = { Directive | Resource VerbObjects "." } EOF ;
Directive   = "@prefix" PNAME_NS IRIREF "." | "@base" IRIREF "."
            | PREFIX PNAME_NS IRIREF | BASE IRIREF ;
Resource    = Iri | BNode | "[" "]" ;
Iri         = IRIREF | PNAME_NS | PNAME_LN ;
VerbObjects = Verb Objects { ";" [ Verb Objects ] } ;
Verb        = Iri | "a" ;
Objects     = TObj { "," TObj } ;
TObj        = Resource | Lit ;
Lit         = String [ "^^" Iri ] | INTEGER | DECIMAL | DOUBLE | "true" | "false" ;
String      = DQString | STRING_LITERAL_SINGLE_QUOTE
            | STRING_LITERAL_LONG_SINGLE_QUOTE | STRING_LITERAL_LONG_QUOTE ;
```

- `ABSIri` 是解开 UCHAR 后经 IRI 校验为绝对的 `IRIREF`。`DQString`、`BNode` 分别取对应格式的 `STRING_LITERAL_QUOTE` 和 `BLANK_NODE_LABEL`。NT 仅允许行内空格/Tab 及 CR、LF、CRLF 行界，注释从词外 `#` 至行尾。TTL 的 PREFIX/BASE 与 SPARQL 关键字均按 ASCII 不区分大小写。@prefix/@base 小写。TTL 和 SPARQL 允许规范空白与词外注释。相邻词须能无歧义地切分，IRI 内的 `#` 保留。支持规范 ECHAR、4/8 位 UCHAR 和 Turtle PN_LOCAL_ESC。拒绝坏百分号、孤立代理项、非法标量、未闭合词法及额外尾随标记。JSON 字符串按 JSON 转义并正确配对代理项。
- IRI 比较采用解析后 Unicode 标量序列的精确相等。按 RFC 解析相对引用时合并路径、移除点段，仅在适用的空路径情形继承基址 query，fragment 始终取自引用。绝对输入保持 RDF 项身份。禁止大小写折叠、NFC、解码 `%2F`、由宿主路径或联网重定向推算 BASE。支持文档内显式 BASE 或可信调用参数的绝对基址。命名空间按声明顺序绑定，未声明前缀产生定位错误。SPARQL/Turtle 的前缀展开仅拼接命名空间与按规范解转义的局部名。NT 输出一律绝对 IRI。[RFC 3987 §2](https://www.rfc-editor.org/rfc/rfc3987#section-2) · [RFC 3986 §5.2](https://www.rfc-editor.org/rfc/rfc3986#section-5.2)
- 同一导入文档内同一空白节点标号复用，两个 `[]` 分配不同节点。跨文档标签分开，重放同一幂等键及内容返回原映射。导出仅在投影后的可见图内分配局部标签。未覆盖的 language/direction literal、RDF 1.2 三元组项、RDF collection、非空属性列表和命名图报告具体语法特性。专用序列化输出用完整类型 IRI、无网络上下文。

JSON-LD 的结构文法如下。`obj{...}` 表示无序成员集合，`arr(X)` 表示零到多项有效 JSON 数组。一切成员必须来自相应产生式且同名至多出现一次。对象键按 JSON 解转义后判重，禁止由 `serde_json::Value` 默认覆盖重复键。使用带位置的 token/visitor 在构造语义树前拦截，成员顺序不影响 `@context`。

```ebnf
JDoc        = JNode | arr(JNode) | obj{ ["@context": Ctx], "@graph": arr(JNode) } ;
JNode       = obj{ ["@context": Ctx], ["@id": JRes], ["@type": Types], { Key: JVals } } ;
Ctx         = obj{ ["@version": 1.1], ["@base": Abs], ["@vocab": Abs], { Name: TermDef } } ;
TermDef     = Abs | obj{ "@id": Abs, "@prefix": true } ;
Types       = JClass | arr(JClass) ;
JVals       = JV | arr(JV) ;
JV          = JSONString | JSONBoolean | obj{ "@id": JRes }
            | obj{ "@value": JSONString, ["@type": JDatatype] } ;
```

这里 `Abs` 是绝对 IRI 字符串。普通 `Name` 取 ASCII 标识符 `[A-Za-z_][A-Za-z0-9_-]*`，禁止关键字别名和前缀/term 递归定义。字符串简定义按 JSON-LD 1.1 的 simple term definition 推导可否作前缀，显式对象定义要求 `@prefix:true`。`Key` 允许绝对 IRI、已声明 compact IRI、映射的 term 或可由本地 `@vocab` 展开的 term，`JClass/JDatatype` 使用词汇位置的展开规则，`JRes` 在 `@id` 位置允许绝对/compact IRI、基址相对引用或空白节点标号。所有展开结果必须是相应角色允许的 RDF 项。没有 `@id` 的节点各自新建空白节点。限文档根上下文或顶层数组各独立节点的局部上下文，`@graph` 中子节点不得再覆写。默认图的 `@type` 展开为 `rdf:type`。裸布尔映射为 xsd:boolean，裸字符串为 xsd:string。数值、时间一律使用显式 `@type` 和字符串 `@value`，避免 JSON number 丢精度。远程/导入上下文、外部加载、命名图、`@list`、`@reverse`、`@language`、`@direction` 和未列关键字均 fail-closed。[相同测量图的 NT](reader/measurement.nt) · [Turtle](reader/measurement.ttl) · [含本地前缀与默认图的 JSON-LD](reader/measurement.jsonld)

### RDF 词项与宿主值

词项保存解转义后的字面词形和绝对 datatype IRI。RDF 同项/连接/`DISTINCT` 按项身份，`FILTER(=)` 按类型值比较。`"01"^^xsd:integer` 与 `"1"^^xsd:integer` 是两个 RDF 项、一个数值。源词形绑定到获权事实及时间片并进入同一宿主事务。从本地原生值首次导出时才生成确定词形。物理编码相同的两条来源仍须有可授权的独立词项见证。无法保真表示的组合在写入前整体拒绝。词法空白和前缀拼写不参与图同构。[RDF 1.1 字面量与项相等](https://www.w3.org/TR/rdf11-concepts/#section-Graph-Literal) · [XSD 数据类型](https://www.w3.org/TR/xmlschema11-2/)

| RDF datatype | 可存值与解析界限 |
| --- | --- |
| `xsd:string` | 按 Unicode 标量保留解转义后的 UTF-8，包括转义换行与空串。短串/词典通过宿主已有编码。 |
| `xsd:integer` | 可选正负号及至少一个十进制数字，以 checked 转换覆盖完整 i64，两端各超 1 必须拒绝。 |
| `xsd:boolean` | 类型字面量接受 `true/false/1/0`，首次导出原生布尔值取 `true/false`。 |
| `xsd:decimal` | 可选符号及十进制数（至少一位数字，可有一点，无指数）。保留 lexical 后精确换算到谓词 `Decimal(38,S)`，无外部尺度时规范 `S=18`，`0≤S≤38`。缩放按有界十进制数字串处理，先消去多余零，再以 checked 系数装入既有 Decimal128。舍入、超 38 位系数及未声明的谓词类型均拒绝。 |
| `xsd:double` | 十进制带可选指数，另含 `INF/+INF/-INF/NaN`。有限词形若变成无限或非零下溢为零，报越界。遵循已有 IEEE binary64 与 `-0 → +0`、单一 NaN 规则。SPARQL 数值比较按 NaN 规则（含自身 `=` false，`!=` true）。既有 PGQ `Cell::float` 仅容有限值。RDF/SPARQL 通过授权行恢复类型与词形，特殊值经字符串型 literal 传输。 |
| `xsd:dateTime` | 首版接受四位年份的 `YYYY-MM-DDThh:mm:ss`，可再加小数点和 1–9 位数字，必带 `Z` 或 `±hh:mm`。要求 Gregorian 实际日期、00–23 时、00–59 分秒、时区最大 ±14:00。无时区、24 时、闰秒及超纳秒精度拒绝。用宽整数校验相减后的 UTC Unix 纳秒再转 i64，包含 MIN/MAX。原生值默认导出 UTC 的 `Z` 词形。 |

普通数据谓词必须有快照固定的类型声明。缺失时不得推测或写入 schema。具象化协议元数据依 [ADR-022](../../../../adr/ADR-022-W3C-RDF-SPARQL-and-Upgrade-Compatibility.md) 单独逐字段校验（例如来源 commit 的无符号表示）。元数据值绝不充当权限授予。[编码实现](../../../../../crates/ontobase-id/src/codec.rs) · [Decimal 精度与尺度](../../../../../crates/ontobase-id/src/decimal.rs)

## 3. SPARQL 与有效时间分片

```ebnf
Query   = { PREFIX PNAME_NS IRIREF | BASE IRIREF } ( Select | Ask | Construct ) EOF ;
Select  = SELECT [ DISTINCT ] ( "*" | Var { Var } ) [ WHERE ] Group Mods ;
Ask     = ASK [ WHERE ] Group ;
Construct = CONSTRUCT "{" [ Tpl { "." Tpl } [ "." ] ] "}" [ WHERE ] Group Mods ;
Tpl     = (Var | Iri) (Var | Verb) (Var | Iri | Lit) ;
Group   = "{" [ Triples [ "." ] ] { Tail [ "." ] [ Triples [ "." ] ] } "}" ;
Tail    = FILTER "(" Expr ")" | OPTIONAL Group | Group { UNION Group } ;
Triples = Triple { "." Triple } ;
Triple  = (Var | Iri | BNode) (Var | Path) (Var | Iri | BNode | Lit) ;
Path    = Step [ "/" Step | "{" UInt "," UInt "}" ] ;
Step    = [ "^" ] Verb ;
Mods    = [ ORDER BY KeyOrder { KeyOrder } ] [ LIMIT UInt [ OFFSET UInt ] | OFFSET UInt [ LIMIT UInt ] ] ;
KeyOrder = Var | ( ASC | DESC ) "(" Var ")" ;
Expr    = And { "||" And } ;
And     = Rel { "&&" Rel } ;
Rel     = Unary [ ( "=" | "!=" | "<" | "<=" | ">" | ">=" ) Unary ] ;
Unary   = [ "!" ] Primary ;
Primary = Var | Iri | Lit | "(" Expr ")" | BOUND "(" Var ")"
        | ( isIRI | isBlank | isLiteral | isNumeric | DATATYPE | STR ) "(" Expr ")"
        | REGEX "(" Expr "," String [ "," String ] ")" ;
```

`UInt` 为十进制非负整数，先校验数位数与累积上界，再参与分配或切片。`Var` 遵循 SPARQL 的 `VAR1/VAR2`，`?x` 和 `$x` 共用一个槽，`?X` 为另一槽。重复出现的槽做 RDF 同项约束。Triple 内的空白节点标号仅在同一 BGP 内作不可投影的存在变量，跨 BGP 复用同名标签报语法错。谓词变量仅通过固定会话的调用者可见谓词集合有界展开，每个分支复用同一授权查询关系。旧插件不能提供该集合时返回 Unsupported。常量也必须在相同作用域解析。语法允许空组，对应一个空绑定。根组枚举空绑定不证明任何节点或事实存在。

所有 BGP 走 `QuerySession.prepare/execute(QueryRelation::Ontology)` 与现有 L1、L2、可见见证和历史授权区间。同一三元组在同一时刻的多种证明先投影为单个可见 RDF 三元组，保留获权支持。BGP 的不同解保留多重性，`UNION` 相加。绑定兼容才合并，区间交集为空就丢弃。限定 `OPTIONAL` 至少共享一个由左侧保证绑定的变量。对左区间 L 和通过右组 FILTER 的获权匹配 R 逐个输出交集，左独有解输出 `L ∖ union(R)` 的各段，右变量未绑定。例：左 [0,10)、右 [3,5) 和 [7,10)，产生两段匹配，余下 [0,3)、[5,7)。只对隐藏右行的数据库仍返回整段未绑定。未绑定变量在 SELECT 结果中缺省，用单独状态表达，`BOUND` 为 false。证据来自每个输出时间片的已授权见证。OPTIONAL 推荐只向 SPARQL 开放，PGQ/GQL 既有诊断继续回归。[会话执行](../../../../../crates/ontobase-query/src/session.rs) · [语言层原生扫描](../../../../../crates/ontobase-cli-sdk/src/language/run.rs)

有界路径的至少一端须有常量或先前获权绑定锚点（未知与隐藏锚点同一空结果）。`^p` 交换方向，`p1/p2` 展开两个带私有中间变量的授权原子。按标准序列义投影中间变量，保留不同中间解的多重性。`p{m,n}` 及 `^p{m,n}` 仅接受常量 `0≤m≤n≤8`，投影到去重端点与半开时间片，`{0,0}` 也须有该时段可见节点证据。重用逐跳扫描、联合见证和事件端点扫描线。禁止使用物理度数或未授权邻接推断存在性。[有界路径实现](../../../../../crates/ontobase-cli-sdk/src/language/run/reach.rs)

FILTER 依 SPARQL 有效布尔值及错误真值表（例如 false 与 error 做 AND 得 false）。表达式错误只淘汰相应解，解析失败、权限插件不支持、取消、超时及预算耗尽终止整个请求。数值比较在 integer/decimal 间精确对齐，double 按规范数值提升，时间换算为 UTC 纳秒。不能比较的项按表达式错误处理。REGEX 仅接受常量模式和空 flags 或 `i`。安全公共子集含字面 Unicode、ASCII 范围字符类、分组、交替、`?`、`+`、`*`、首尾锚定和转义元字符，拒绝字符类运算、嵌入 flags、Unicode 类、反向引用、环视和计数重复，禁止转交宿主任意正则。编译一次，经逐 token 白名单检查、编译大小与 CPU 工作扣费后使用锁内 Rust `regex`。对获权文本做非锚定匹配，`i` 测试只承诺与标准一致的 ASCII 大小写折叠子集，对超出该子集的组合诊断为不支持。[SPARQL FILTER 和正则](https://www.w3.org/TR/2026/WD-sparql12-query-20261201/#func-regex)

一次点查按标准解序列执行排序、投影、DISTINCT、OFFSET、LIMIT。排序键允许未投影变量。预先规定稳定的公开绑定二级排序（按展开的 RDF 项及词形，空白节点用当前获权结果范围内标签），保留不同值之间的确定性。复用已授权见证，不以物理 FactId、隐藏分支顺序或词典 ID 打破平局。全历史模式以全部获权输入有效端点切片，在**每片**独立应用多重性、ORDER、DISTINCT 和分页。仅当相邻输出的绑定、多重性、名次与获权见证仍相容时合并。ASK 在点时刻返回布尔。全历史另给布尔为真的区间并集（空集表示始终 false）。CONSTRUCT 使用模板替换、丢弃未绑定或 RDF 角色不合法的实例，输出去重。每一条候选还须以同一 `QuerySession` 核实构造出的三元组本身确实获权，交集有效见证后才能序列化，避免用常量或调换变量制造不存在的边。

未交付语法包括无界 `*`、`+`、`{m,}`、超过 8 跳、变量界、任意长路径组合、路径对象、`SERVICE`、`GRAPH`、`FROM`、写操作（含 INSERT/DELETE/LOAD/CLEAR）、聚合及子查询。对可识别的这些特性返回带方言、特性、起止位置的 `UnsupportedFeature`，不降级、不发网络请求。正则内 `*`、`SELECT *`、数据中这些关键字按各自语法上下文处理。未知拼写为 `SyntaxError`。未声明可见类型为作用域内统一诊断。

## 4. 配额、位置与实施工作量

以下为拟冻结的单请求上限，实际使用所有适用宿主/传输配额与此表的较小值。剩余时间、取消标志、字节、访问与行数贯穿解析、解析 IRI、绑定、分支、历史回放、排序、筛选和结果序列化。分支或一次请求内多条输入记录不能重置预算。计数与乘法使用 checked 运算。

| 计量 | 上限与扣费点 |
| --- | --- |
| RDF 输入与输出 | 每文档 8 MiB 原始 UTF-8，最多 65,536 个三元组（含重复输入、语法糖展开和具象化元数据），独立标号最多 8,192 个。单词项 64 KiB，IRI 4 KiB，深度 32，各前缀及命名项合计 64。流式按字节检查，大字符串/JSON 数组在分配前收费。 |
| SPARQL 解析与规划 | 查询 64 KiB、4,096 个 token、32 层、64 个具名变量、一个 BGP（含展开后的内部原子）至多 64 个原子、8 个 UNION 分支、4 层 OPTIONAL、8 跳。全请求累计至多 256 个绑定后模板。超过边界在进入下一级前失败。 |
| FILTER | 每模式 256 字节，编译表示 64 KiB。Unicode 匹配文本每项 64 KiB。检查 `模式长度 × 文本字节`，逐次从剩余匹配工作总量 8,388,608 中扣除。编译和求值均受请求时限，拒绝最坏运行时不可界定的正则模式。 |
| 执行和返回 | 首版不超过既有 JoinOptions 默认 1,000,000 visits、250,000 probes、100,000 rows、64 MiB、10 秒，含中间见证、区间端点事件、排序键、序列化和累积结果行。LIMIT/OFFSET 各 ≤100,000，LIMIT 不免除扫描预算。预算不足整体返回结构化错误。 |

源位置使用 0 基 UTF-8 byte span `[start,end)` 与 1 基 Unicode 标量行列，Tab 计一列，CRLF 计一行。非法 UTF-8 的位置按首个错误前缀定位，EOF 用零宽 span。JSON 包裹的表达式定位到文档内 token，在可用时附 JSON Pointer。报错只提调用者输入中的位置、公开特性/错误种类，不附数据库内容。验收构造中文或非 BMP 字符位于坏 token 之前、CRLF、代理项、恰等上限及上限加一的正负对照。[现有 parser 上限](../../../../../crates/ontobase-cli-sdk/src/language/parser.rs) · [Join 配额](../../../../../crates/ontobase-query/src/join/budget.rs)

| 首审通过后的工作包 | 估算人日 | 完成证据 |
| --- | ---: | --- |
| 词法、IRI/BASE、typed term 与位置，NT/Turtle 读写 | 3–4 | 逐项独立图同构、边界与负例 |
| JSON-LD 本地展开、具象化与宿主导入导出绑定 | 3–4 | 三格式往返、重开库审计、授权双库非干扰 |
| SPARQL 解析、BGP 绑定与有界 FILTER/路径 | 3–4 | 精确位置、正则/预算边界、逐跳证明与四方言对拍 |
| 时态 UNION/OPTIONAL、投影分页和受约束 CONSTRUCT | 2–3 | 补区间、见证、多重性与隐藏右行对照 |
| CLI/Python/MCP、旧消费者夹具、类型与包门禁 | 3–4 | [专项验收契约](../acceptance-contract.md) 的交付矩阵 |

合计 14–19 人日，可并行格式与查询两路，两路共享词项/授权模型。先以一份同时含同值异词、重复来源和历史授权到期的图跑通“写入—导出—SPARQL”纵切，再扩格式。若共用宿主接口无法原子接收词项、证明或受管槽变更，或标准读者发现语义偏差，优先回到评审点确认范围，禁止以私有扫描、放宽格式或新增产品依赖救场。
