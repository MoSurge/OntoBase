# Windows x64 · CPython 与 PEP 561

源码 `2b9e74807c71a864254350fcd62e2918e5d8905b` 使用 Rust 1.90.0 MSVC dev profile 构建完整引擎 CLI 与 `cp310-abi3-win_amd64` wheel。下列 5 格使用相同制品，在源码树外新建常规 CPython venv，仅从本机文件安装。构建退出 0。[编译与 SHA-256](2b9e748-build.log)

| CPython | 发行包、CLI 与实际运行 | 退出码 |
| --- | --- | --- |
| 3.11.9 | [原始日志](2b9e748/3.11.log) | 0 |
| 3.12.10 | [原始日志](2b9e748/3.12.log) | 0 |
| 3.13.2 | [原始日志](2b9e748/3.13.log) | 0 |
| 3.14.10 | [原始日志](2b9e748/3.14.log) | 0 |
| 3.15.2 | [原始日志](2b9e748/3.15.log) | 0 |

每格核验了 `py.typed`、3 个运行时导出、10 项构造器与方法签名，以及 3 个故意修改 stub 的双向漂移反例。严格 mypy 正例通过，负例命中指定行和错误码 9/9。同步释放 GIL、异步取消、RDF 词形、两种治理视图、独立恢复及 CLI 对拍通过。每格都在真实 RDF 导入的发布边界两侧取消一次，重开核对零发布或原回执，段包取消也按相同口径对照。

| Windows 候选制品 | SHA-256 |
| --- | --- |
| `ontobase.exe` | `ae1cb6f3ed5b7ce6aa37f3a8ee53f5144442a85a9e53d7701d2e4dd54250a439` |
| `ontobase-0.2.0-cp310-abi3-win_amd64.whl` | `a97343bb293c0e9a3f16867d07ca889922711826045ebe86883e393971c1f187` |

复跑时由安装了 mypy 的控制解释器运行下列命令，每次指定一个目标 CPython。

```text
python quickstart/wheel_matrix.py --typing --w3c --python TARGET_PYTHON --minor 3.13 --wheel CANDIDATE_WHEEL --cli CANDIDATE_CLI --output result.log
```
