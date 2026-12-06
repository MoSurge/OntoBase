# Maintenance memory and telemetry

Follow an incident across the three memory tiers. The example checks interval boundaries, visibility and telemetry gaps, then restores the history from a stand-alone bundle.

从仓库根目录运行下列命令，核对迟滞状态的进入与恢复、历史可见性与段包重启结果。使用 `--serve --cli ontobase` 可向实际 Agent 暴露恢复库。

```shell
python examples/bitemporal-memory-telemetry/run.py --offline
```

[English setup and live mode](../README.md#maintenance-memory-and-telemetry) · [中文运行指南](../README.zh-CN.md#双时态记忆与遥测)
