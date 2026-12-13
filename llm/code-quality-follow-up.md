# 代码质量审查备忘（临时）

## 仍需核对的流程

| 范围与入口 | 需要核对的边界 |
| --- | --- |
| [翻译回执](../crates/translation/src/execution/batches.rs) | 记忆分片写入失败时，恢复依赖回执文件仍可读写。需核对磁盘写满、回执写入时进程被终止后，重启能否正确区分已保存的译文与结果未知的请求。 |
| [补丁构建](../crates/core/src/engine_tasks/patch.rs)与[文件恢复](../crates/core/src/patching/recovery.rs) | 各引擎产物的构建验收、跨平台权限与文件占用、真实断电及磁盘空间耗尽时的恢复。 |
| [模型请求](../crates/translation/src/provider.rs)与[流式响应](../crates/translation/src/provider_stream.rs) | 真实服务商的非标准事件、长连接中断和跨协议历史回放，尤其是大体积加密推理内容。 |
| [桌面工作台](../crates/desktop/src/workbench_ui.rs)与[分页数据](../crates/core/src/workbench/paged.rs) | 快速切换项目、筛选和编辑时的并发刷新与草稿保存顺序。 |
| [项目管理](../crates/core/src/projects.rs)、[缓存](../crates/core/src/catalog/cache.rs)、[数据迁移](../crates/core/src/project_migrations/)与[目录迁移](../crates/core/src/relocation.rs) | 旧项目跨版本迁移、并发写入与缓存失效、目录迁移中断后项目身份、文本 ID、译文和校对数据的一致性。 |
| [设置与凭据](../crates/core/src/settings.rs)与[消耗记录](../crates/core/src/metrics.rs) | 密钥生命周期及跨版本配置、长时间并发任务的用量快照和中断恢复。 |

## 尚未系统审查的范围

- [Python 适配器](../adapters/)与[共享组件](../adapters/components/)中的跨引擎重复实现、资源读写和大文件内存占用。
- [原生工具与运行组件](../tools/)以及[构建和打包脚本](../scripts/)中的子进程生命周期、依赖和发行包一致性。开发脚本的本机代理例外已单独核对。
