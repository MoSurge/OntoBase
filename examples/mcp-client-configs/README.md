# MCP client configurations

Use the local stdio bridge with a native server or an authenticated loopback endpoint. The offline smoke test runs both transports and verifies discovery, four tools, grammar retrieval and taint escalation.

从仓库根目录运行下列命令，以真实子进程验证两种传输和四个工具。Claude Desktop 和 Cursor 的配置及 GUI 验证边界见运行指南。

```shell
python examples/mcp-client-configs/run.py --offline --cli ontobase
```

[English setup and live mode](../README.md#connect-claude-desktop-or-cursor) · [中文运行指南](../README.zh-CN.md#claude-desktop-与-cursor)
