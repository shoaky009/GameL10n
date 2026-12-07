# VNTextPatch 游戏脚本

内置 29 个脚本解析器，覆盖 22 个引擎系列。来源为 MIT 许可的 [VNTextPatch-net8 固定版本](https://github.com/rafael-vasconcellos/VNTextPatch-net8/tree/c173e4d6aa73090fef9da66229a1eee06eed675f)。

## 资源与运行条件

表中资源均为已解包脚本。扩展名用于筛选，匹配还需检查脚本结构。[封包组件](../templates.md#封包组件)

“SJIS”表示中文需要额外的运行时编码与绘制支持，通用解析器会拒绝原编码无法表示的译文；可通过智能适配补足代理和字体。“Unicode 字体”表示编码可存储中文，仍需字体覆盖。

| 引擎／脚本格式 | 解析器键 | 候选资源 | 条件与限制 |
| --- | --- | --- | --- |
| AdvHD / WillPlus | `AdvHd` | `.ws2` | 支持已识别指令版本的姓名、对白和选项。变长回填重定位跳转，保留未改文字的原字节。默认严格 CP932，可传入固定 SJIS 隧道映射。 |
| ArcGameEngine | `Age` | `.bin` | SJIS；同目录的 `CHINIT.BIN` 可提供角色名 |
| Artemis 二进制 | `ArtemisAsb` | `.asb` | UTF-8、Unicode 字体；对应的 ASB 指令结构 |
| Artemis Lua 表 | `ArtemisAst` | `.ast` | UTF-8、Unicode 字体；需要 `ast` 数据表 |
| Artemis 文本 | `ArtemisTxt` | `.art`、`.txt` | SJIS；Artemis 命令与文本结构 |
| CatSystem2 | `CatSystem` | `.cst` | SJIS；CST 脚本，不含外层封包 |
| Cyberworks C,system | `CSystem` | `.a0` | SJIS；对应的脚本布局 |
| Ethornell／BGI | `Ethornell` | `.bgi`、无扩展名 | SJIS；可识别的 BGI 脚本结构 |
| KaGuYa | `Kaguya` | `.dat`，常见 `message.dat` | SJIS；仅消息表格式，不泛指所有 DAT |
| Kirikiri KS | `KirikiriKs` | `.ks`、`.txt` | 回填 UTF-16；运行时需接受该编码并配置中文字体；角色名标签依游戏而异。自动识别会排除属于 TyranoScript 运行时的 data 目录。 |
| Kirikiri SOC | `KirikiriSoc` | `.soc` | 同 KS 文本处理；运行时需接受 UTF-16 |
| Kirikiri 编译 TJS | `KirikiriTjs` | `.tjs` | UTF-16 字符串、Unicode 字体；仅 `TJS2100` 编译格式，不含任意 TJS 源码 |
| Majiro | `Majiro` | `.mjo` | MJO V1/X1 的对白、静态菜单文字和注音。运行时计算的参数保留在原指令中。默认严格 CP932，可显式读写固定 SJIS 隧道映射。 |
| Musica | `Musica` | `.sc` | SJIS；对应的文本命令格式 |
| Mware | `Mware` | `.nut` | Squirrel v2 编译脚本；按文件编码需要 SJIS或 Unicode 字体 |
| Propeller／Stuff Script Engine | `Propeller` | `.msc` | SJIS；对应的 MSC 指令版本 |
| QLIE | `Qlie` | `.s` | SJIS 文件需要运行支持，Unicode 文件需要中文字体。封包支持见 [QLIE 模板](qlie-filepack3-systemfont.md#封包脚本模板) |
| RealLive | `RealLive` | `.rl`、`.txt` | SJIS；已经解包的单个场景二进制，不是整个 `SEEN.TXT` 容器 |
| Ren'Py | `Renpy` | `.rpy` | UTF-8、中文字体；对白、旁白及菜单文字；不处理 `.rpyc`、`.rpa` 或 Python／资源路径字符串 |
| ShSystem | `ShSystem` | `.hst` | SJIS；对应的指令结构 |
| Silky's／AI6WIN 选项表 | `SilkysMap` | `.map` | SJIS；对应的 MAP 结构 |
| Silky's／AI6WIN 消息 | `SilkysMes` | `.mes` | SJIS；对应的 MES 指令版本 |
| Softpal | `Softpal` | `.src`，常见 `script.src` | SJIS；同目录必须同时有 `TEXT.DAT`、`POINT.DAT`，回填会更新脚本及文字表 |
| SystemNNN 开发格式 | `SystemNnnDev` | `.nnn` | SJIS；对应的开发脚本布局 |
| SystemNNN 发布格式 | `SystemNnnRelease` | `.spt` | SJIS；对应的发布脚本布局 |
| TmrHiroAdvSystem 指令 | `TmrHiroAdvSystemCode` | `.srp` | SJIS；对应的 SRP 指令结构 |
| TmrHiroAdvSystem 文字表 | `TmrHiroAdvSystemText` | 无扩展名、`.dat`、`.txt` | SJIS；逐条长度前缀的文字表，须完整满足长度及文本检查；上游没有固定扩展名 |
| Whale | `Whale` | `.txt`、无扩展名 | SJIS。自动识别要求文件中有可解析出选项或台词的 Whale 指令，或形如 `【角色】「台词」` 的完整对白。确认脚本后也会提取旁白和括号独白。 |
| [YU-RIS](yuris.md) | `Yuris` | `.ybn` | 默认严格 CP932，可显式传入固定 SJIS 隧道映射；`YSTB` 场景依赖同目录 `ysc.ybn` 命令表，另支持 `YSCF` 配置文字；运行支持需另验 |

标识为 `engine.vntextpatch-<小写解析器键>`。私有加密、指令和资源布局需进一步适配，无固定后缀的格式需符合候选发现规则。

## 使用与验证

保留原目录层次及伴随文件，尤其 Softpal 三类文件和 YU-RIS 命令表。先完成原文回填，再选段试译，确认显示、选项、控制标签与换行后全量翻译。

未修改资源保留原字节，修改后由解析器更新文本、长度、偏移和指令。编码构建失败仍保留译文，可在补足运行支持后复用。

BGI 封包小样支持 `._bs` 等带 V1 脚本头的成员，提供 `bgiV1Samples` 区分结构无法解析、动态语义未覆盖和已解析的静态文本。动态事件仍需单独确认覆盖范围。使用现有 Python V1 解析与回填能力时，可根据脚本成员和诊断定位待补足的部分。中文解码、初始化脚本中的字体家族名及选择字符集需结合游戏版本和试译确认。

AdvHD 或 Majiro 使用 VNTextProxy 时，适配器为各剧本统一规划字符映射，沿用已有 `sjis_ext.bin` 的槽位顺序。构建和校验时，AdvHD 传 `advHdEncoding`，Majiro 传 `majiroEncoding`。两者的值均为 `{"source":"cp932","output":"sjis-tunnel","mapping":"…"}`，其中 `mapping` 为按槽位顺序排列的实际字符。独立提取补丁时，输入编码选 `sjis-tunnel` 并传入相同映射。适配器负责输出映射和游戏实际加载的运行组件。[VNTextProxy 运行组件](../components/vntextproxy-runtime.md)

Majiro 内置解析器的对白提取沿用去除首尾布局空白的文本身份，回填时保留原始布局。通过内置解析器或引用它的 Majiro 外置适配器生成补丁时，宿主按原文边界处理译文额外添加的首尾空白，并对实际写入文本进行一致性校验。补丁差异比较也使用相同的文本边界，工作台和翻译记忆保留完整译文。

PSB SCN 使用独立组件，相关格式见 [SCN 组件](../components.md#scn-文本语义)。
