# Sprint 10 · 量化点积内核复评

基线为 `59c75ab`。本轮沿用同一 OSEG bit-plane 字节、槽定义摘要、MUVERA 投影、候选预算和穷举计时程序。首轮四项召回缺口与第二轮两项速度缺口均有原始记录。[首轮面板](../release/retrieval/README.md) · [第二轮面板](../retune/blind/README.md) · [冻结的评测口径](../preflight/benchmark-contract.md)

## 单次 128 查询盲测

五个面板各有 128 个查询、五档掩码、五轮交替 A/B，每档的 P95 取全部 640 个样本的 nearest rank。两套 MUVERA 语料的五档召回均达到 0.95，各自 5% / 25% / 100% 的 P95 加速均超过 2×，MRL 同时通过。正式脚本退出 0，违例列表为 `[]`。[逐档实测](blind/README.md) · [机器判定](blind/gates.json) · [退出码](blind/exit.txt)

| 语料与选择率 | 基线 ANN P95 | 本轮 ANN P95 | 本轮优化穷举 P95 | P95 加速 | Recall@10 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 合成 5% | 6.829 ms | 3.340 ms | 10.945 ms | 3.277× | 1.00000 |
| 合成 25% | 26.884 ms | 14.794 ms | 51.130 ms | 3.456× | 1.00000 |
| 合成 100% | 35.590 ms | 31.687 ms | 200.186 ms | 6.318× | 0.97891 |
| SQuAD 5% | 15.601 ms | 14.634 ms | 39.710 ms | 2.714× | 0.97656 |
| SQuAD 25% | 38.907 ms | 36.370 ms | 195.852 ms | 5.385× | 0.97266 |
| SQuAD 100% | 136.158 ms | 130.638 ms | 766.135 ms | 5.865× | 0.97031 |

两库 0.5% 与 1% 的召回均为 1.00000。MRL 的 256d / 512d 最低召回分别为 0.98047 / 0.98984。五个盲测面板共 16,000 条记录的 24 个非计时字段与第二轮逐条相同，包括候选顺序、精排顺序、真值、实际计分数和原始字节读取数。[逐例核验](blind-comparison.txt) · [机器与输入摘要](blind/environment.json)

## 整数精度

每四个带符号的查询权重构成一张 16 项子集表。设 `m = Σ min(qᵢ, 0)`，对每项保存 `subset_sum − m`。残差落在 `[0, 131068]`，低、高字节用 AVX2 `VPSHUFB` 查表。需要第 17 位的表额外记录一个 16 位选择掩码。按位平面的权重累加后，用 `i64` 恢复共同偏置与 RaBitQ 中心化项，再按原顺序乘以校正因子和查询尺度。

独立参考核直接遍历原始量化坐标，计算 `Σ qᵢ × (2 × levelᵢ − (2ᵇ − 1))`。逐位比较覆盖 1–9 bit、奇数输入维度、65,536 维、正负极值、零分、批尾以及可见行掩码下的同分排序。[专项日志](gates/nibble-numeric.txt)

8,192 维无进位测试的 LUT 占 65,536 B，所有分组都需要进位时共占 73,728 B。旧表占 1,048,576 B。顺扫按可见掩码每批最多取 32 行，在 8 KiB 查表块内复用码面。单行 4-bit 内核按 1、2、4、8 的位权直接归约四个位面。Windows x64 实机走 AVX2，同时显式调用纯 Rust 标量路径对拍。用 Rust 1.90.0 编译可调用新单行和批量内核的独立程序，可见 `VPSHUFB`，`VPGATHERDD` 指令为零。[汇编核查](gates/assembly.json)

## 校准与磁盘字节复核

只使用各语料查询 0–31，五档每档共 320 个 Top-10 位置。SQuAD 各档分别命中 320、320、316、312、313 个。合成库命中 320、320、320、320、316 个。两套语料的 320 条查询／选择率组合与上一轮逐条比较，排名、候选、访问计数与真值全部一致。[SQuAD 校准](calibration/real/README.md) · [合成库校准](calibration/synthetic/README.md)

合成库 5% / 25% 首次校准的 P95 加速为 3.096× / 2.711×。紧接 SQuAD 校准后，复用同一组 32 个合成查询再测一次，实测为 3.074× / 3.559×。正式盲测前已记录源码对象、冻结槽定义和校准结果。两库重建的 OSEG 大小分别为 672,129,920 B 和 417,340,672 B，两个完整文件的 SHA-256 均与各自基线相同。[重复校准](calibration/synthetic-repeat/README.md) · [运行前冻结记录](freeze.json) · [OSEG 摘要](oseg-sha256.json)

## 样本对拍

从仓库根目录运行以下命令，用归档输入摘要及逐查询数据与 `59c75ab` 对拍。验证包含原始候选顺序、精排结果、独立真值与实际访问计数，耗时单独按冻结的 P95 口径比较。

```shell
python docs/validation/phase1/sprint10/nibble/compare.py calibration
python docs/validation/phase1/sprint10/nibble/compare.py blind
python docs/validation/phase1/sprint10/nibble/probe.py
```

第三条命令从 Git 提取冻结的旧、新内核，用相同种子生成 5,000 行 8,192d 码，逐行核对独立整数真值，并分别测量查询构表、单行与批量点积。每项预热 3 次，采 31 个样本。构表中位耗时从 272.13 µs 降至 77.73 µs，P95 从 292.97 µs 降至 95.20 µs。[独立微基准](gates/kernel-probe.txt)

## 本机门禁与历史回归

Windows x64 上，格式、Clippy、严格依赖审计及 Rust 1.90.0 工作区构建均退出 0。工作区串行执行 54 组测试汇总，共 257 passed、0 failed、14 ignored。首次在沙箱执行时，两个 MCP HTTP 测试发起回环 TCP 连接被 Windows 以 10013 拒绝。允许回环连接后，同一工作区命令完整通过。[fmt](gates/fmt-windows.txt) · [Clippy](gates/clippy-windows.txt) · [cargo-deny](gates/deny-windows.txt) · [workspace 测试](gates/test-windows.txt) · [MSRV](gates/msrv-windows.txt) · [沙箱原始输出](gates/test-sandbox.txt)

既有稠密 ANN 的 1M × 1,024d 四档各命中 160/160，5% / 25% 档实际计分占可见行 3.748% / 1.392%。跨模态 MVCC 在四个写者、两个读者并发下完成 50,000 次插入与 50,000 次删除，512,000 次状态比对中差异为 0、幽灵节点为 0。[百万 ANN](gates/ann-1m.txt) · [十万次 MVCC](gates/mvcc-100k.txt)
