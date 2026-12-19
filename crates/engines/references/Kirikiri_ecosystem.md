# KiriKiri 2 / KiriKiri Z 的脚本与资源分流

## 从入口找对白

KAG3 是场景脚本系统。上游 Z 版的 `startup.tjs` 会加载 `KAGParser.dll` 再执行 `system/Initialize.tjs`，示例对白在 `scenario/first.ks`。Krkr2Compat 也能在 Z 上加载 KiriKiri 2 风格脚本。判别具体游戏时，从启动脚本跟到实际调用的场景，取一段有姓名或连续对白的内容。遇到 KS 标签和明文时先试 `KirikiriKs`。若现有 KS 只含标题或菜单，继续检查跳转目标和场景卷。解包后的 SCN 由 PSB 解码器读出 `scenes` 和对白字段时，可用组件 `kirikiri-scn-text` 读写。资源索引、框架名和脚本后缀各自只提供一层线索。[KAG3 示例](https://github.com/krkrz/kag3/tree/1f3ab309106d210e3169bbbe0fb4e066ae463b42/data) · [Krkr2Compat 说明](https://github.com/krkrz/Krkr2Compat/blob/e0981111f319317bc29e5270673f7b05c6dd4f29/00README.txt)

KAGEX3 的模板包含成组的 `KAGEnv*.tjs`，配套的 `KAGParserEx.dll` 加载后替换 `KAGParser` 类。其 KS 示例的 `seladd` 标签用 `text` 表示选项文字、`storage` 表示跳转目标。若游戏启用 `multiLineTagEnabled`，标签行末的空格加反斜杠与下一行开头的分号构成续行。提取、回填时按整个标签区分可见文字与参数，保留跳转和续行结构。[KAGEX3 模板及示例](https://github.com/krkrz/krkr2/tree/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/branches/kag3ex3) · [KAGParserEx 语法](https://github.com/wtnbgo/KAGParserEx/blob/61d5f1e65f500b5aef5a621333f86f3457939b31/readme.txt)

若 KS 小样漏提了选项或把跳转目标也送去翻译，可复制 `kirikiri-kag-fields`。按已核对的宏声明登记显示字段，例如 `{'seladd': {'text': 'choice'}}`。对同一原脚本取标签与普通对白的位置，合并互不重叠的修改。多行标签和动态参数由支持相应语法的读写器处理。

## 定位脚本与渲染层

处理 `.tjs` 时先读解包后的文件头。`TJS2100\0` 字节码可用内置 `KirikiriTjs` 检查字符串常量。对照显示位置筛选台词，保留资源名和内部标识。可读 TJS 源码则跟踪其加载、标签处理和显示调用。KAG3 的 `MessageLayer.resetFont` 会在 `defaultFace == 'user'` 时选 `userFace`。KAGEX3 模板还提供纯脚本 `TextRender.tjs`，负责字形布局、注音和行首行尾禁则。核对反馈来自哪个显示层，再查该层的默认值与覆盖项。字体覆盖、原文保留和回读见 `reference/Kirikiri_text_encoding.md`。[MessageLayer](https://github.com/krkrz/kag3/blob/1f3ab309106d210e3169bbbe0fb4e066ae463b42/data/system/MessageLayer.tjs) · [TextRender](https://github.com/krkrz/krkr2/blob/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/branches/kag3ex3/template/system/TextRender.tjs)

## 受保护 XP3 与内嵌过滤插件定位

部分商业 KiriKiri 游戏使用带 `hnfn` 辅助名称记录的受保护 XP3（`infoFlags` 含 `0x80000000`），其 `File/info` 内常为 MD5 别名，且可能存在哈希碰撞或保护用 `startup.tjs` 同名条目。自动准备阶段会对含 `hnfn` 的 XP3 补充真实扩展名、内置字体与不同长度脚本样本摘要，并在检出受保护 XP3 时自动扫描同目录非辅助 EXE 的 Cx 控制块与内嵌 zlib PE；后续可直接复用 `xp3-hnfn` 按真实路径检索成员并按稳定的 `record_id` 做追加式回填，原样保留未改记录与索引顺序。

加密过滤器（常见为 CxDec / `cxdec_tpm.dll` 或定制 `.tpm` 插件）常常不以明文形式出现在磁盘 DLL 中，也不会在主程序里直接出现 `TVPSetXP3ArchiveExtractionFilter` 的静态调用点，而是以压缩或混淆载荷内嵌在主程序内，启动时经内存 PE 加载器解压后通过 `V2Link` 调用引擎内部函数表注册回调。因此遇到明文扫描未命中时，不要长时间对密文做字节暴力猜测或下载大型外部方案库：先复用自动准备结果或 `xp3-cx` 的 `scan_binary` 检查明文/反码标志及内嵌 zlib PE 插件；若仍未直接命中，则通过 `inspect_pe_imports` 定位 `VirtualAlloc` / `VirtualProtect` / `LoadLibrary` 候选点，用 `inspect_pe_code` 反汇编并**向上追查直接调用者**以定位内存加载器与加密载荷。取得控制表与分支参数后，可复用 `xp3-cx` 的 `CxProgram` / `CxScheme` / `cx_transform`（或接入自定义 `execute_xcode`）。

对于 `hnfn` 过滤 XP3 + PSB `.scn` 组合，可直接复制 `xp3-hnfn-scn` 组件（连同 `xp3_hnfn`、`xp3_cx`、`kirikiri_scn_text`、`kirikiri_scn_parallel` 与 `validation_units`）并用 `use_engine_reference` 固定共享库：先通过 `verify_scn_filter` 在至少 2 个不同长度的受保护 `.scn` 上同时核对明文 Adler-32、`PSB\0` 文件头与 `SceneText` 提取，再用 `inspect_font_members` 核对 `embfontlist.tjs` 及内置 `.otf`/`.ttf` 的简体覆盖，最后在 `src/adapter.py` 中以 `HnfnScnAdapter` + `run_cli` 接入 `probeReads`/`probeRanges`、多卷 `.scn` 并行提取与 `validation_context` 复提校验，必要时通过 `extra_archive_edits` 仅在译文构建路径接入 `sfnt-patch-font`。

## KrkrzExtract 运行记录

KrkrzExtract 面向 KrkrZ，运行记录只覆盖游戏在已走过的场景中实际读取的资源。已有记录可定位原版在该场景加载的成员。估算整体文本覆盖时，用 `xp3-member-index` 的 `list_members` 对照原版各卷可读的标准 XP3 索引，找出其他章节与分支。从目标成员的实际内容选择 KS、编译 TJS 或 PSB/SCN 解析器。用一条变长译文构建小样，从游戏应加载的卷重新提取，核对译文和未改条目后判断回填能力。[KrkrzExtract 支持范围与记录限制](https://github.com/xmoezzz/KrkrzExtract/blob/3c8a2758f25d82195bfdc6a6e2857d2028fbdd87/README.md#L8-L13)

上游生态指南提供项目索引，采用 Unlicense。所引引擎与插件各有自己的许可。KrkrzExtract 采用 GPL-3.0。[生态指南](https://github.com/pantsudev/krkrz_ecosystem_guide/tree/6c3aa53a66be7d9abfecfaaacd3667a1014201d5) · [KrkrzExtract 许可](https://github.com/xmoezzz/KrkrzExtract/blob/3c8a2758f25d82195bfdc6a6e2857d2028fbdd87/LICENSE)
