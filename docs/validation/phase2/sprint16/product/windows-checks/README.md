# Windows CPython 候选验收

[0.4.0 主清单](v04/checks.json) 对应 `e0f6b2b` 的 Windows x64 MSVC Release [CLI](../cli-build.txt) 与 [cp310-abi3 完整引擎 wheel](../wheel-build.txt)。两件制品与 [U1–U7 升级验收](../upgrade/old-candidate.json) 中的候选 SHA-256 一致。[Twine 严格检查](v04/twine.txt)和 [Markdown 渲染](v04/readme.txt) 采用发行工具固定版本。wheel 的 RECORD 覆盖全部 8 个非自引用条目。

常规 CPython [3.11](v04/cp3.11.txt)、[3.12](v04/cp3.12.txt)、[3.13](v04/cp3.13.txt)、[3.14](v04/cp3.14.txt)、[3.15](v04/cp3.15.txt) 均通过。每个解释器都通过了 PEP 561 双向签名检查、静态消费者正例与 10/10 个预期诊断、RDF 与 CLI 对拍、同步释放 GIL、异步取消、RDF 与段包发布前后取消，以及移除源实例后的恢复检查。

[升版前清单](pre-bump/checks.json) 对应本地 Sprint 16 代码的 Release 构建。其版本字段仍为 `0.3.1`，制品与已公开的 v0.3.1 分开保存并独立计算 SHA-256。CLI 与 wheel 均从当次构建结果各固定一份，跨五个解释器复用。该结果只证明清单所列字节，不替代任何后续重编译或升版结果。

[运行脚本](run.py) 先核对 Cargo 与 Python 包版本、wheel 的 RECORD 全部非自引用行、PEP 561 文件和原生扩展，再跑 Twine 严格校验、内嵌 Markdown 渲染与原版 [wheel_matrix.py](../../../../../../quickstart/wheel_matrix.py) 的 `--typing --w3c`。每格在检出树外新建独立 venv，离线无依赖安装。所有包内版本、原生模块版本、安装分发元数据和构建版本必须一致。日志保留退出码、实测耗时与诊断，仅将本机路径前缀替换为占位符并去除行尾空白。

首次工具检查发现本机环境使用 readme-renderer 46.0 且缺少 Markdown 后端，按 [发布工具清单](../../../../../../release/tool-requirements.txt) 在临时目录单独加载 44.0 与 cmarkgfm。Windows 沙箱长临时路径下，3.11 创建 venv 的 ensurepip 子进程退出 1，改用系统默认临时目录。首次类型测试中 `_native.Origin()` 的返回类型是 `Never`，其后的版本赋值负例不可达。将该赋值前移后，原生版本被识别为 `str`，对 `int` 的错误赋值与直接构造不透明来源句柄分别产生预期的类型错误。五格重新从头执行，保留全部十个负例的断言。

## 复跑

从仓库根目录运行，`$tools` 指向已安装锁定发布工具的解释器。先在检出树外配置临时目录，`$interpreters` 为从 `3.11` 到 `3.15` 的五个常规 x64 解释器绝对路径的 JSON 对象，`$output` 必须是新路径。保持提交对应版本号与输入制品一致。

```powershell
$p = 'docs/validation/phase2/sprint16/product/windows-checks'
& $tools -B "$p/run.py" --cli $cli --wheel $wheel --interpreters $interpreters --output $output
& $tools -B "$p/verify.py" $output
```

离线复核已归档的 0.4.0 主结果可直接运行 `python -B docs/validation/phase2/sprint16/product/windows-checks/verify.py docs/validation/phase2/sprint16/product/windows-checks/v04`。将末尾目录改为 `pre-bump` 可复核升版前结果。
