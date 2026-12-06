# Async Agent tool loop

Run the offline decisions against the installed wheel. The optional live OpenAI Agents SDK adapter uses the same three decision-bound tools.

从仓库根目录运行下列命令，验证检索、上下文展开、污点审批、受信正例、同步 GIL 释放与异步取消。在线模型模式与密钥要求见运行指南。

```shell
python examples/agent-loop-adapter/run.py --offline
```

[English setup and live mode](../README.md#async-framework-loop) · [中文运行指南](../README.zh-CN.md#异步-agent-框架)
