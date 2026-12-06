# Constrained extraction and approval

Submit raw model output to the host and review identity proposals separately from action tickets. Build the Rust reviewer with `cargo +1.90.0 build --locked --release -p ontobase-cli-sdk --example review_host` first.

从仓库根目录构建可信 Rust 宿主并运行下列命令。示例验证七个非法样例全部拒绝，以及合法身份归并、授权审核和行动幂等重放。Windows 的可执行文件后缀为 `.exe`。

```shell
python examples/constrained-extraction-agent/run.py --offline --host target/release/examples/review_host
```

[English setup and live mode](../README.md#constrained-extraction-and-independent-review) · [中文运行指南](../README.zh-CN.md#受限抽取与双重审核)
