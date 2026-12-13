# 代码质量审查备忘（临时）

优先保持兼容性、已有数据和正常运行成本。已核对日志拼接、适配会话与问答、任务收尾、翻译调度和回执、补丁安装与恢复、两种模型协议的请求和流式响应、工作台选区、术语取样及消耗分组。下文按具体流程列出待决事项和审查缺口。

## 需要先确认的取舍

| 事项 | 现状与可能收益 | 需要权衡的问题 |
| --- | --- | --- |
| [结果未知时重发请求](../crates/translation/src/execution/planning.rs) | `retry_uncertain_requests` 默认为真。排队取消的请求可以直接续接，已发出但没收到完整响应的请求可能已计费。[工作台](../crates/desktop/src/workbench_ui.rs)的继续对话框未单独提示重复计费风险。 | 是否在重发结果未知的请求前单独确认？若默认跳过，需保留现有任务的选区、预览来源和重译标识，并提供继续处理这些文本的入口。 |
| [排队时刷新并发上限](../crates/core/src/translation_tasks.rs) | 每个等待中的任务约每 250 毫秒重新读取并解析[全局设置](../crates/core/src/settings.rs)。缓存并发上限可以减少磁盘读取。 | 是否要求直接编辑设置文件后立即生效？只监听应用内保存会改变外部修改及读取错误的可见性。 |
| [日志存储格式](../crates/core/src/logs.rs) | 旧日志混有多行消息和 JSON 诊断。当前读取器遇到独立的合法 JSON 行会结束消息，正文中的 `123` 或 `null` 也会触发。显式记录消息边界可以消除歧义。 | 是否值得引入新格式并维护旧日志读取兼容性？ |
| [会话历史存储](../crates/engines/src/adaptation_session.rs) | 历史已增量写入，保存时仍会复制待追加消息和偏移表。长会话可先测量这部分峰值内存。 | 降低复制开销能否抵消持久化逻辑的复杂度？需保留写入中断、快照失败后重试和旧会话恢复的保证。 |
| 大模块拆分 | [识别与补丁任务](../crates/core/src/engine_tasks.rs) 和 [智能适配](../crates/engines/src/adaptation.rs) 都包含多项职责。根据变更频率和调用边界拆分可降低定位成本。 | 大范围移动代码会增加审查和合并成本。是否等相关职责下次改动时再局部拆分？ |

## 仍需核对的流程

| 范围与入口 | 需要核对的边界 |
| --- | --- |
| [翻译回执](../crates/translation/src/execution/batches.rs) | 记忆分片写入失败时，恢复依赖回执文件仍可读写。需核对磁盘写满、回执写入时进程被终止后，重启能否正确区分已保存的译文与结果未知的请求。 |
| [补丁构建](../crates/core/src/engine_tasks.rs)与[文件恢复](../crates/core/src/patching.rs) | 各引擎产物的构建验收、跨平台权限与文件占用、真实断电及磁盘空间耗尽时的恢复。 |
| [模型请求](../crates/translation/src/provider.rs)与[流式响应](../crates/translation/src/provider_stream.rs) | 真实服务商的非标准事件、长连接中断和跨协议历史回放，尤其是大体积加密推理内容。 |
| [桌面工作台](../crates/desktop/src/workbench_ui.rs)与[分页数据](../crates/core/src/workbench/paged.rs) | 大选区反复翻页的开销，快速切换项目、筛选和编辑时的并发刷新与草稿保存顺序。 |
| [项目管理](../crates/core/src/projects.rs)、[缓存](../crates/core/src/catalog/cache.rs)、[数据迁移](../crates/core/src/project_migrations/)与[目录迁移](../crates/core/src/relocation.rs) | 旧项目跨版本迁移、并发写入与缓存失效、目录迁移中断后项目身份、文本 ID、译文和校对数据的一致性。 |
| [术语](../crates/core/src/terminology.rs)、[设置与凭据](../crates/core/src/settings.rs)与[消耗记录](../crates/core/src/metrics.rs) | 大术语表的影响范围统计、密钥生命周期及跨版本配置、长时间并发任务的用量快照和中断恢复。 |

## 尚未系统审查的范围

- [Python 适配器](../adapters/)与[共享组件](../adapters/components/)中的跨引擎重复实现、资源读写和大文件内存占用。
- [原生工具与运行组件](../tools/)以及[构建和打包脚本](../scripts/)中的子进程生命周期、依赖和发行包一致性。开发脚本的本机代理例外已单独核对。
