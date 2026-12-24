# 架构与模块边界

依赖方向为 `Desktop → Core → Engines → Translation`。Core 也直接使用 Translation。桌面和命令行通过同一套 Core 服务处理项目和任务。

| 模块 | 职责与源码入口 |
| --- | --- |
| Translation | 文本模型、翻译请求、校验和译文存储。[translation](../crates/translation/src/lib.rs) |
| Engines | 引擎探测、适配、扩展和资源验收。[engines](../crates/engines/src/lib.rs) |
| Core | 项目、任务、翻译与安装编排。按项目控制正在进行的修改与取消。[core](../crates/core/src/application.rs) |
| Desktop | CPUI 界面、窗口和输入。UI 类型和事件循环在此层使用。[桌面入口](../crates/desktop/src/main.rs) · [视图](../crates/desktop/src/views/mod.rs) |

## 适配器与原生工具

Rust 管理模型会话、预算、工具调度和验收。Python 负责格式调查和资源解析。正式适配器通过 UTF-8 JSON CLI v1 与宿主通信。[适配器协议](adapters/protocol.md)

内置解析器按注册信息接入发现与执行流程。智能适配的格式特征、样本选择、模板准备和独立验收由对应的格式或引擎模块提供。共享流程负责读取预算、取消、候选排序、执行和验收结果。[内置解析器注册](../crates/engines/src/service/builtins.rs) · [资源发现规则](../crates/engines/src/adaptation_context/families.rs) · [组件清单](../crates/engines/prompts/adapter-components.json)

自研原生工具位于 `tools/`，FFI 和平台 API 封装在独立组件，通过进程协议或明确 ABI 接入。现有 VNTextPatch 使用 NativeAOT，执行隔离工具使用 AppContainer 限制生成代码的权限。[原生工具](../tools) · [执行隔离](adapters/execution-isolation.md)

## 任务与数据

Core 管理项目状态和操作顺序。同一项目的资源修改串行执行，切换页面仍可查看运行进度，已提交结果随项目数据保存。[数据目录与迁移](data-storage.md)

翻译引擎可供多次任务使用。Core 为新翻译任务分配 ID，续跑时从项目记录恢复同一 ID，用它识别该任务已经遇到的拒译。每次执行单独持有取消句柄和进行中的请求。已收到的响应随项目保存，恢复时先处理这些响应，再调度新的请求。

智能适配会话的恢复记录保存资源相对路径与摘要、已提交的历史位置，以及可能已经开始执行的工具调用。续接时从当前项目重新解析资源路径，并按记录恢复对话；历史读取索引和本次运行的临时缓存随会话实例释放。

智能适配重新验收时，若新提取的全部文本字段、顺序和警告与已有结果一致，验收和翻译预览共用这份数据。Python 适配器通过文件返回提取结果时，宿主可在读取时逐条比对原文或预期译文。完全吻合时省去第二份文本列表。若顺序、数量、内容或警告有差异，或适配器需要回读文本作为校验上下文，宿主仍保留完整结果。共享数据不会跳过原有的提取、回填、回读或资源校验步骤。[资源验收](../crates/engines/src/service/verification.rs)

项目主任务和提前翻译都结束后，Core 释放该项目的全量提取结果和工作台缓存。浏览和校对优先读取已保存的分页数据。术语提取优先复用实时预览或已有原文缓存。需要从项目文件加载全量原文时，只有本次任务持有这份数据，待审核的候选术语可以独立保留。[提取缓存](../crates/core/src/application/analysis.rs) · [分页工作台](../crates/core/src/workbench/paged.rs) · [术语提取](../crates/core/src/terminology.rs)

游戏项目的版本升级集中在 Core 的 `project_migrations` 模块。每个游戏独立记录已完成版本，新增升级步骤与对应的数据校验、恢复逻辑一同放在该目录。[项目迁移入口](../crates/core/src/project_migrations/mod.rs)

仓库目录和技术路线见 [AGENTS.md](../AGENTS.md)。
