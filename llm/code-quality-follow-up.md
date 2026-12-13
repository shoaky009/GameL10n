# 代码质量审查备忘（临时）

审查基线为 `f6c105b`。本轮主要覆盖日志拼接、智能适配与修复会话、识别任务收尾及桌面端适配问答。后续审查以保持现有行为、兼容性和运行成本为前提，不扩展功能。

## 需要先确认的取舍

以下四项尚未决定是否实施。

| 事项 | 现状与可能收益 | 需要权衡的问题 |
| --- | --- | --- |
| [日志存储格式](../crates/core/src/logs.rs) | 旧日志混有多行消息和 JSON 诊断。当前读取器遇到独立的合法 JSON 行会结束消息，正文中的 `123` 或 `null` 也会触发。显式记录消息边界可以消除歧义。 | 是否值得引入新格式并维护旧日志读取兼容性？ |
| [会话历史存储](../crates/engines/src/adaptation_session.rs) | 历史已增量写入，保存时仍会复制待追加消息和偏移表。长会话可先测量这部分峰值内存。 | 降低复制开销能否抵消持久化逻辑的复杂度？需保留写入中断、快照失败后重试和旧会话恢复的保证。 |
| [重复回答识别](../crates/engines/src/adaptation_flow.rs) | 等待回答时，若用户明确提交的文本与已保存指令相同，`recover` 可能将其视为普通续接，漏记本次问答。 | 是否在 [Core 续接入口](../crates/core/src/engine_tasks.rs) 与引擎之间显式区分提交回答和普通续接？需兼顾现有调用方，并避免普通续接重复记录答案。 |
| 大模块拆分 | [识别与补丁任务](../crates/core/src/engine_tasks.rs) 和 [智能适配](../crates/engines/src/adaptation.rs) 都包含多项职责。根据变更频率和调用边界拆分可降低定位成本。 | 大范围移动代码会增加审查和合并成本。是否等相关职责下次改动时再局部拆分？ |

## 尚未系统审查的范围

优先级表示建议的审查顺序。个别调用点已随上游流程检查，仍需沿各自入口核对完整流程。

| 优先级 | 范围与入口 | 重点 |
| --- | --- | --- |
| 高 | [翻译任务](../crates/core/src/translation_tasks.rs)、[批次执行](../crates/translation/src/execution/) | 调度、并发许可、重试与限流、取消后续接 |
| 高 | [补丁构建](../crates/core/src/engine_tasks.rs)、[安装与卸载](../crates/core/src/patching.rs) | 构建、覆盖、卸载和中断恢复时的文件与状态一致性 |
| 高 | [模型供应商协议](../crates/translation/src/provider.rs)、[流式响应](../crates/translation/src/provider_stream.rs) | 请求组装、增量解析、错误处理及不同协议的兼容性 |
| 高 | [桌面工作台](../crates/desktop/src/workbench_ui.rs)、[工作台数据](../crates/core/src/workbench.rs) | 文本列表刷新、编辑保存和选中状态同步 |
| 中 | [项目管理](../crates/core/src/projects.rs)、[缓存](../crates/core/src/catalog/cache.rs)、[数据迁移](../crates/core/src/project_migrations/)、[目录迁移](../crates/core/src/relocation.rs) | 缓存失效、项目身份、文本 ID、译文和校对数据保留 |
| 中 | [Python 适配器](../adapters/)、[共享组件](../adapters/components/) | 跨引擎重复实现、资源读写和大文件内存占用 |
| 中 | [术语](../crates/core/src/terminology.rs)、[设置与凭据](../crates/core/src/settings.rs)、[统计](../crates/core/src/metrics.rs) | 数据读写、配置兼容、凭据生命周期和统计口径 |
| 中 | [原生工具与运行组件](../tools/)、[构建及打包脚本](../scripts/) | 子进程生命周期、运行依赖和发行包一致性 |
