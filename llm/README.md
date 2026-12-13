# LLM 参考资料

本目录保存面向智能体的任务指引、工具调用步骤和上下文参考。供人阅读的用户说明、协议和维护文档位于 [docs](../docs/README.md)。

- [代码质量审查备忘（临时）](code-quality-follow-up.md) 汇总仍需核对的流程和未系统审查的范围。
- [智能适配工具使用指引](adapter-development.md)：按任务选择内置能力、调查资源、验收与发布。
- [识别速度与模型用量](recognition-efficiency.md)：减少模型往返与本地探测工作量的方向、样例和衡量方法。
- [基于真实游戏的识别优化自动化方案](adaptation-optimization-workflow.md) 约定从游戏目录运行基线、筛选高收益改动、验证家族复用和生成对照报告的流程。
- [第三方适配工具接入计划](adaptation-tool-integration.md) 说明核心能力、技术取舍和一次交付的验收条件。
- [智能适配回放回归](../docs/development.md#智能适配回放回归) 与 [extract-adaptation-replay.py](../scripts/extract-adaptation-replay.py) 用于离线验证宿主工具契约、上下文、调度与数据稳定性（不评估真实模型能力或 Token 收益）。
- [智能适配日志调查 skill](../.agents/skills/review-adaptation-logs/SKILL.md)：用 `$review-adaptation-logs` 调用，先统计、再按失败阶段和调用 ID 定位，控制排查时的上下文用量。

这些文件供按需查阅，不是程序运行时自动加载的提示词，也不随桌面发行包分发。运行时指令与参数定义仍由 `crates/engines/src/adaptation_flow.rs`、`adaptation.rs` 和 `adaptation-tools.json` 提供；修改本目录不会改变模型请求。
