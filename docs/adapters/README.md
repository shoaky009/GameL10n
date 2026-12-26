# 引擎库与格式支持

先确认资源格式和加载条件。同名引擎可能使用不同的封包、脚本和字体，兼容性以当前游戏的资源验收和运行结果为准。

智能适配还可按需调用固定的 GalTransl Python 工具库，查看全部 101 个引擎与格式条目的能力边界。[GalTransl 参考库与完整引擎目录](galtransl-reference.md)

## 引擎与格式能力表

| 引擎或格式 | 可用能力 | 适用条件 |
| --- | --- | --- |
| [VNTextPatch 脚本](engines/vntextpatch.md) | 内置解析器 | 已解包脚本，按格式表核对编码和伴随文件 |
| [KaGuYa TBLSTR](engines/kaguya-tblstr.md) | 文本表与关联脚本组件 | 四字节对齐 ARC/ARI 或 UF01 内嵌索引，按布局核对引用与中文运行 |
| [KiriKiri SMIL / SmileCrypt](engines/kirikiri-smil-smile.md) | 内置适配器 | 已确认过滤器的独立 XP3，支持 PSB SCN 与部分源码脚本 |
| [Siglus / Scene.pck](engines/siglus.md) | 内置适配器 | 已确认场景、显示调用和字库布局 |
| [LiLiM SFA16 / AOS v2](engines/sfa16-aos-v2.md) | 内置适配器 | AOS v2 剧情脚本，中文入口须匹配运行程序 |
| [Ren’Py RPYC2 与混合资源](engines/renpy-rpyc.md) | 组合模板 | 松散脚本、RPA/ARC 3.0 与无路径冲突的源码组合 |
| [YU-RIS](engines/yuris.md) | 内置解析器 | YSTB、YSCF、命令表及可选 SJIS 隧道 |
| [WillPlus WSC](../../adapters/willplus/willplus_wsc.py) | 封包与脚本组件 | ARC v1 中带八字节结束参数的 WSC v2 子集，支持对白、姓名、选项与变长跳转回填。[指令格式参考](https://github.com/kevlu123/VN-Patching-Tools/blob/766c2565c6acbdc2f31f58fa99f3bae72dd85dea/Ws2Explorer/Ws2Explorer/Scripts/lib/wsc_op_list.py) |
| [EAGLS / ALIS SCPACK](engines/eagls-scpack.md) | 脚本组件 | 完整成员的解析与回填，封包和中文运行另行确认 |
| [Flash AVM1](engines/flash-avm1.md) | 脚本组件与组合模板 | FWS/CWS 顶层动作的 UTF-8 常量池，支持变长回填和分支重定位 |
| [Unreal Engine 本地化资源](engines/unreal-locres.md) | 语言文件读写、封包识别 | 标准 LocRes v0–v3，以及 Pak 与 IoStore 索引特征 |
| [UnityFS 与 SerializedFile](engines/unity-serialized-text.md) | 容器组件与资源识别 | UnityFS 节点提取与重建、v22 TextAsset 读写与本地化对象定位，v20 Utage 可按布局复用随包工具 |
| [QLIE 封包适配、字体与启动](engines/qlie-filepack3-systemfont.md) | 脚本组合模板、中文字体补丁和启动组件 | ImoScripter FormatType=1，带外部密钥的 PACK 3.0 与 Hash 1.3，带内置密钥的 PACK 3.1 与 Hash 1.4。支持系统字体布局及配套的 Locale Emulator 启动入口 |
| [AliceSoft System4 AIN 与 FNL](engines/system4-ain14-msg1-fnl.md) | 脚本组件、组合模板和字形组件 | AI2 封装的 MSG1 对话支持变长回填。FNL 按原字形尺寸补字，运行字库路径按游戏确认 |
| [Artemis PFS](engines/artemis-pfs.md) | AST 组合模板与覆盖卷参考 | PFS v8、UTF-8 AST 2.0 或无版本声明的位置表，覆盖加载按游戏确认 |
| [NekoSDK / ADVSCRIPT2](engines/nekosdk.md) | 封包与脚本组件、组合模板 | NEKOPACK4A 和已确认的 CP932 对白记录 |
| [AI5V / SILV MES](engines/ai5v-mes.md) | 脚本组件 | 已解包的 0x80 字表式 MES，按已知指令读写 CP932 内联文本 |
| [Whale DAT v2](engines/whale-dat.md) | 封包与脚本组件 | CRC64 索引，已确认原始标题的脚本卷及可匹配文件名的媒体成员 |
| [Valkyria DAT / SDT](engines/valkyria.md) | 参考解析 | 完整语义、变长跳转和运行支持由当前适配器验证 |

## 引擎库管理

在“全局引擎库”按引擎或来源查找版本，查看兼容游戏和同类引擎经验。

- **启停**。停用引擎或模板后，其版本退出新项目匹配，后续智能识别与适配也会跳过其全部经验。重新启用时，只有勾选的经验会恢复使用。现有项目仍可使用已固定版本。
- **删除版本**。在版本空闲时删除外置包。已有文本、译文和补丁保留，需要重新提取或生成补丁时先识别。
- **删除引擎**。在“概览”中一次删除所选外置引擎或模板的全部版本、所属经验、兼容记录和激活记录。确认框显示版本数和经验数。游戏项目中的原文、译文和已生成的补丁会保留。
- **版本反馈**。确认当前补丁“效果正常”后，程序可清理旧版本，其他项目仍在用的版本保留。[版本反馈与修复](automatic-adaptation.md#版本反馈与修复)

## 开发入口

适配器身份按引擎或资源结构命名，游戏样本与验证记录放入兼容记录。仓库内置实现位于 `adapters/` 和 Engines，用户发布的版本保存在应用数据目录。[正式适配器](artifacts.md#正式适配器)

- [开发与兼容性指南](developing.md) · [识别与智能适配](automatic-adaptation.md) · [CLI 协议](protocol.md) · [包识别声明](recognition.md)
- [封包与模板](templates.md) · [文本与运行组件](components.md)
