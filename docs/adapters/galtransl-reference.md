# GalTransl 引擎参考库的覆盖范围

智能适配可在本地查询 GalTransl-GalGameReverse-Skill 的全部 101 个引擎与格式条目，按需读取指南或调用 Python 模块。每个条目给出适用布局、已实现操作和公开接口。单个游戏可交付的补丁范围由其实际封包、剧本、字体及加载方式决定。[逐项引擎目录](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/catalog/engines.md)

## 固定版本的内容

| 上游范围 | 随包内容和用途 |
| --- | --- |
| 引擎与封包 | `engines/` 全部 827 份资料，含 101 个登记条目的主指南、子主题和 GARbro 封包笔记。索引关联了 211 个不同的 Python 模块。 |
| 解析与回填 | `python/` 的 235 个 Python 文件、JIS 字符表和 KiriKiri 格式数据。可按指南调用具体的识别、解包、字段提取或重建函数。 |
| 格式索引 | `catalog/` 的全部 10 个文件，包含 GARbro 的 681 条封包和 10 条脚本注册，以及 msg-tool、VNTextPatch、SExtractor 的来源登记。能否写回取决于对应写入器及适配条件。 |
| 共用资料 | `guides/` 的 11 份指南、1 份翻译交付状态模板、40 份来源与许可文件，以及上游的 README、SKILL 和许可证。 |
| 外部工具 | 随包提供 CialloHook、UIF 与 Rizin 的 5 份说明文件。相应的 Windows 二进制和配套数据留在上游仓库。上游记录了 CialloHook、UIF 和转区 DLL 的分发许可缺口。GameL10n 自带的运行组件见[组件表](components.md)。 |
| 上游维护文件 | `tools/` 的 7 个目录维护脚本、`tests/` 的 90 个文件及仓库 CI、开发配置供上游维护和验证使用。 |

当前共享库取自上游提交 `d94f9e13efc4d5300f3715c4c69dbb78495823c0`。固定记录的 `upstreamRevision` 用于引用上游源码，`revision` 和 `librarySha256` 用于查找和校验 GameL10n 实际打包的工具库。同一上游提交可对应多个工具库版本。智能适配优先使用适配器源码已绑定的 GalTransl 版本，其次使用会话记录的版本，两处都没有记录时使用安装包的默认版本。发布的适配器记录所用版本和 SHA-256。Siglus 的 Python 探针使用适配器绑定的 Siglus 工具库，通用引擎指南仍从 GalTransl 读取。[版本与内容哈希](../../third_party/engine-tools/current.json) · [上游来源和许可](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/provenance/NOTICE.md)

## 从资源证据选择接口

智能适配可用 `search_engine_references` 按引擎、格式或来源查询，再用 `inspect_engine_reference` 读取对应指南与源码。用 `run_engine_python` 试用样本。正式适配器用 `use_engine_reference` 固定经验证的依赖。已有项目可复制的组件和组合模板可直接从工具结果进入。[组件](components.md) · [组合模板](templates.md)

- **TyranoScript 与 ASAR**。先确认脚本和封包布局。上游提供基于 UTF-8 剧本的对白、说话人、选项处理及 ASAR 工作区回填。可从 `tyrano` 条目取得接口和格式限制。[Tyrano 指南](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/engines/tyrano.md)
- **AGSI / SB2**。脚本模块可操作已解包的字符串池。PAK 还需匹配索引、压缩方法和密钥。查询命中后仍要确认对应封包的写回或覆盖路径。[AGSI 指南](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/engines/agsi.md)
- **ExHibit RLD 与 SystemC FPK 的中文回写**。调用 `exhibit_extract.rebuild` 或 `systemc_extract.pack` 时，`hook="none", force_cp932="off"` 只生成资源和 JIS 字符映射。可用生成的 `uif_config.json` 将复提的代理字符还原为译文。游戏内显示还需适用的字库或运行组件。
- **图片与字库**。TLG 的 PNG 转换需要 Pillow，YU-RIS YDG 图像与字库工具的部分操作还需要 fontTools。标准便携 Python 不含这两项可选依赖。[YU-RIS YDG 格式](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/engines/yuris/ydg.md)

格式样本能验证索引、字段身份、原文往返和修改后复提。游戏兼容记录还要核对剧情、姓名、选项等覆盖，确认保留原项目 ID 与校对数据，并通过实际加载补丁和实机试译确认显示。[验收与版本反馈](automatic-adaptation.md#验证与产物)
