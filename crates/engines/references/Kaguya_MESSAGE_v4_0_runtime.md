# KaGuYa MESSAGE v4.0：条件性运行研究

适用脚本头：[SCR-MESSAGE]ver4.0。现有 KaguyaScript 已实现消息、名称、选择项的读写；先复用内置 parser，不重复开发。
包装层须保留原 UnitId/id、ResourcePath、Locator、Context、Speaker、Kind，以继续使用已有翻译记忆。
同一 MessageGroup 的多条消息共享一个姓名字段，提取仍保留各条姓名的 ID，并通过 sharedTextGroup 标识关联。包装层须保留该字段。同组姓名采用一致译文，部分回填时共享字段使用已提供的译文。其他消息组即使原文姓名相同，也可以各自修改。
解析和 CP932 原字节往返通过，只证明资源处理；没有证明中文在游戏中可遍历、布局和绘制。

## 公开工具及研究

- Kaguya_Tool 支持配套的 GBK 回填工具，README 记录了同厂游戏的测试。MsgFile.cs 包含 SCR-MESSAGE 4.x 和可配置的读写编码，可用于调查编码方案的适用条件。参见 [Kaguya_Tool](https://github.com/crskycode/Kaguya_Tool)、[MsgFile.cs](https://github.com/crskycode/Kaguya_Tool/blob/main/MsgTool/MsgFile.cs)。
- GalTransl 的引擎研究记录了 MESSAGE v4 的资源结构、多消息共享姓名、F040/F041 控制字符和公共 JIS 映射方案。参见 [KaGuYa 研究](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/main/engines/kaguya.md)。
- 本仓库的 KaGuYa 解析器来自 VNTranslationTools，上游还提供通用 SJIS tunnel 运行支持。参见 [VNTranslationTools](https://github.com/arcusmaximus/VNTranslationTools)。

上述资料用于确定候选方案。采用候选编码或映射前须结合实际游戏版本验证脚本读取、文字绘制、控制码及字体支持。引用 Kaguya_Tool 和 GalTransl 时遵守各自的源码许可边界。

## 已调查原始运行库

Graphics.dll SHA256：E1292E3D47D1C65F4AE52A30B1159A476137422BD7A9272A5A2E0129F3CB0684。
仅在该哈希及 MESSAGE v4.0 签名均确认时复用以下静态线索：TextInitialize → RVA 0x3A8E0 → 0x3AC20；
RVA 0x3AD8A 调用 CRT_ismbblead，原目标 RVA 0x41248。它们是调查入口，没有已验收的 PE 补丁。
未知哈希不套地址，使用 inspect_pe_imports/inspect_pe_code 沿当前导入与调用链重新定位。

F040/F041 是已调查版本中的玩家姓名控制码。其他 PUA 码位尚须检查遍历、控制码和绘制支持，不能直接当作中文字库槽位。
TextOutA 的字节解释必须与最终编码/字形方案一致；不能仅更换字体或全局切换 CP936。
在原字体 +24 参数下，独立 GDI 测得 YaHei 字宽约 18、MS Gothic 约 24；SimHei/SimSun 的独立测量相近。
这些数据只说明候选字体的测量差异，没有证明实际游戏中的换行、绘制和姓名输入正确。

## 下一步验证

保留完整 Unicode 译文，在补丁生成时对实际输出文本统计严格 CP932 不可编码字符，再检查可用码位容量。
尚无译文时先用少量代表中文验证机制；不要求先全量翻译，也不把完整文本送给模型计数。
缺字数量是当前译文的数据，不能固化为通用常量。映射只能在补丁生成边界应用，不覆盖翻译记忆的真实中文。
针对当前运行库验证实际字节遍历、TextOutA 字形、字体宽度/换行、F040/F041 姓名控制和全部补丁路径。
完成资源和结构验收后可以发布用于试译的版本，须明确标记 runtimeStatus=not-tested，不能宣称已验证中文运行。
未经验证的 PE 补丁仍是研究材料，不因脚本提取或字体测量通过而自动打包应用。

本文是只读参考；copy_adapter 不将它复制到可编译的适配器源码中。
