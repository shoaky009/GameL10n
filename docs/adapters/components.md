# 文本与运行组件

组件提供局部的解析、编码、字体或启动能力。先确认当前资源适用，再接入适配器并做完整验收。

| 需要 | 组件或入口 |
| --- | --- |
| EAGLS 脚本、KaGuYa 表格 | `eagls-script`、`kaguya-tblstr`、`kaguya-uf01`、`kaguya-wfl1` |
| Unity 封包与序列化资源 | `unityfs-bundle` 按节点读取与重建封包，`unity-serialized-file` 读写小端 v22 TextAsset。[UnityFS 与 SerializedFile](engines/unity-serialized-text.md) |
| AliceSoft System4 消息表 | `system4-ain` 检查 AI2 封装的 MSG1，按槽位变长回填 |
| 局部回填 | `patch-locations` 按资源分组本次译文的原始文本位置 |
| XP3 过滤器与重建 | `xp3-adler` 检测过滤器，`xp3-smil` 处理 SMIL 映射，`xp3-hnfn` 读写 `hnfn` 辅助索引并追加式重建，`xp3-cx` 提供参数化 Cx 变换与内嵌 PE 扫描，`xp3-hnfn-scn` 组合 `hnfn` 过滤 XP3 与并行 PSB SCN CLI v1 运行时，`xp3-hxv4-scn` 提供 Hxv4 认证 XP3 并行 PSB SCN CLI v1 运行时、局部回填与扁平补丁校验，`xp3-yuz-cx` 读取和局部回填已确认配置的 Yuz CX 场景，`xp3-sen-readback` 校验 `sen:` 追加式回填 |
| KiriKiri 场景、对白字体和预渲染字库 | `kirikiri-kag-fields`、`kirikiri-scn-text`、`kirikiri-scn-parallel`、`kirikiri-puppet-dialogue-font`、`kirikiri-addfont`、`kirikiri-tft` |
| CP932 与隧道编码 | `cp932-glyph-map`、`sjis-tunnel`、`gdi-text-bridge`、`vntextproxy-runtime` |
| 字体诊断 | `inspect_font_coverage` 检查 SFNT/TTC 覆盖，`windows-font-metrics` 检查 GDI 和 GDI+ |
| 位图字库与图集 | `bitmap-font` 根据原字格校准补字样式，也可单独生成灰度字形、基线偏移及前进量 |
| 独立补丁字体 | `sfnt-patch-font` 生成 TTF/OTF，用真实译句核对覆盖、Windows 选中的字体及笔画 |
| 字体和启动 | `gdi-text-bridge`、`gdiplus-font-bridge`、QLIE 字体与启动器、`system4-fnl-glyph` 按字号回读字槽、核对补字位图 |

上表仅列出常用分类，完整组件列表、参数、示例和限制随注册条目维护。[组件注册表](../../crates/engines/prompts/adapter-components.json) · [新增组件与开发指南](developing.md)

查询和复制组件时使用完整 ID。只给出 ID 前缀时，工具会列出匹配的完整 ID，供下次调用选择。

`inspect_font_coverage` 按字体面检查 Unicode 映射。TrueType 子集字体可能保留字符映射却删掉字形数据。检测到的空字形计入 `missing`，也单列在 `emptyGlyphs` 中。用 `patchTextQuery` 查询反馈原句时，`missingInQuery` 和 `emptyGlyphsInQuery` 只列出查询文字中的问题码位。空格等允许留白的字符保留原有映射判断。其他轮廓格式、引擎回退和实际绘制效果需要结合渲染结果判断。

整套替换已确定用途的 SFNT/TTC 字体时，`preserveSource` 可以用原字体和真实文本筛选候选。指定资源与文本类型后，工具按文本 ID 读取该范围的补丁译文，同时检查原字体能显示的原文字符。首次提取或同一资源内存在多套样式时，可提供该字体对应的原文和译文文件。每个候选分别返回译文缺字和原文字形损失的数量与示例，完整码位保存在本地报告中。

## 接入与版本管理

用 `copy_adapter_components` 取得所需组件。分析探针放在 `work/`，正式依赖放在 `src/tools/` 并登记发布清单。需要 VNTextPatch 的组件会自动绑定该工具。使用 `use_engine_reference` 固定共享库。预编译组件由项目工具准备脚本构建。[正式适配器](artifacts.md#正式适配器) · [工具准备](../development.md#工具准备)

从 `inspect_adapter_component` 获取参数、配置示例和可用的 `probeCall`。宿主管理预编译启动器的随附源码并一起发布。排查组件故障时，可以通过组件 ID 和具体源码路径检查所需片段。

组件可登记 `recommendedWith`。检查或复制配套解析器，或者通过解析器的小样检查时，工具会返回建议组件的适用范围和接入入口。模型根据实际资源决定是否采用。

具有 `sampleCheck` 的组件可用完整小样核对解析、原文往返及组件支持的中文复提。在 `adapter-components.json` 中登记 `sampleDiscovery`，同一组候选文件名、后缀及文件头规则用于目录发现和 Python 输出的小样筛选，伴随资源可声明同目录同名的索引后缀。复杂文件结构可登记专属的匹配函数。仅显式声明 `sampleDiscovery.autoTrial: true` 的组件参与首轮目录自动试用，每个组件最多执行一次样本检查，并为已启用的内置原生解析器候选预留一个试用名额。已有整表自动组合入口的组件可通过发现条件接入模板。无法通过文件特征识别的格式（如加密的 EAGLS 脚本）由封包成员试验或显式指定小样。小样通过后仍需验收当前适配器和全部选中资源。[KaGuYa TBLSTR](engines/kaguya-tblstr.md)

## 固定解析器与校验上下文

从 `tools.gamel10n_host` 导入 `parser`、`component`，以 JSON 请求调用固定宿主。例 `parser(request, "Renpy")`。解析失败时，`parser` 在异常中保留工具报告的脚本路径、文件偏移和底层原因。若原生调用栈包含 VNTextPatch 方法，异常也会指出出错的解析函数。脚本路径对应传给解析器的输入文件。[宿主接口](../../adapters/components/gamel10n_host.py)

大型资源适配器可复制 `validation-units`，通过 `run_with_validation_context(request, dispatch)` 接入外层入口。完整验收失败且实测文本提取较慢时，自动适配会向尚未接入的适配器提示一次这一选项。宿主已独立复提时，`dispatch(request, context)` 的校验分支可直接比较 `outputUnits`、`originalUnits` 与 `translations`。普通补丁构建或旧宿主传入 `None` 时，按需读取原文或成品。两条路径都执行适配器的结构、编码和字体校验。手动接线也可在提取响应声明 `validationContextVersion: 1` 并调用 `validation_context(request)`。[适配器协议](protocol.md#构建与校验)

适配器接入局部回填时，可在入口调用 `run_with_patch_locations(request, adapter, partial=..., full=...)`。它在探测成功时登记位置能力，并给 `adapter(request, write_resources)` 提供一个供构建和校验共用的写入函数。位置齐全时尝试局部处理，位置缺失或组件返回 `False` 时执行完整处理。校验报错会向上传递。伴随文件继续由适配器负责。[局部回填接口](../../adapters/components/patch_locations.py)

提供局部回填函数的组件可登记 `partialBuildCall`。当提取和局部构建均较慢时，自动适配按发布包中的路径与源码摘要推荐写入器。组件也可用 `partialBuildMatch` 登记适用的引擎变体和已使用的读取组件，在适配器尚未接入写入器时提示一次。[组件目录](../../crates/engines/prompts/adapter-components.json)

全量校验需要重复构建脚本的适配器可选用 `member-readback`。构建器核对译文、保留字段和全部选中 ID 后，将各输出卷中已修改成员的明文摘要随构建结果返回。校验器按实际加载顺序从最终封包读回记录中的每个成员，并核对索引、未改数据和伴随文件。Yuz CX 的 `write_scene_volumes` 已提供这条路径。其他格式可复用同一组件，提供自己的成员定位与完整性检查。[成员回读接口](../../adapters/components/member_readback.py)

## 结构与编码检测

修复对白缺字、部分字偏小或偏细时，宿主从反馈对应的补丁和保留的原始资源定位对白字体，在已有的回填验收中复查同一句译文。已明确报告缺失的字、或修复前主字体能显示而修复后丢失的字，会在绑定明确时触发验收失败。外观反馈中原先就由备用字体承担的字保留实机确认。字体读取器按资源布局注册，当前支持通过存档选字、单个 Hxv4 替换卷和内置字体表的 KAG 游戏。无法确定绑定的布局继续走常规资源验收。[对白字体验收入口](../../adapters/components/dialogue_font.py)

封包签名只用于初筛。XP3 过滤器须以成员内容和校验确认。SMIL 适配保留原始成员别名，回填按该身份定位。[SMIL 支持范围](engines/kirikiri-smil-smile.md)

带 `hnfn` 顶层名称记录的 XP3 可用 `xp3-hnfn` 按真实路径和 `info` 别名检索成员、在 `probe` 中按范围读取索引，并按稳定的 `File` 记录号执行过滤读写与追加式重建，保留原有辅助记录、子块与未改成员；默认保留原 `adlr`（适配以原校验作为 `hnfn` 与过滤键的封包），也支持在无哈希碰撞时更新唯一 `adlr`。[hnfn 读写接口](../../adapters/kirikiri/xp3_hnfn.py)

参数化 CxDec 变体可用 `xp3-cx` 复用对称分段与双稀疏字节变换（`cx_transform`）及标准 `CxProgram` 表达式求值，支持 LCG/MT19937、自定义控制表与分支序、标准 `cxdec.tpm` `--data--`（`PARAMS`/`TABLE`）解析（`extract_cxdec_tpm_data` / `CxProgram.from_cxdec_tpm_params` / `scheme_from_cxdec_tpm_pe`）或独立回调；同时提供 `scan_binary` / `extract_embedded_pe` / `find_embedded_pe` 与面向 CLI v1 探测范围的 `probe_embedded_pe`，定位并校验明文/反码 Cx 标志、标准 `--data--` 参数块与内嵌 zlib 压缩 PE 插件。所有参数须由目标程序确认并在多个真实成员上核对明文 Adler-32。[CxDec 组件接口](../../adapters/kirikiri/xp3_cx.py)

过滤 XP3（带 `hnfn` 或通过 `require_hnfn=False` 处理无 `hnfn` 的受保护封包）配合 PSB `.scn` 时，可用 `xp3-hnfn-scn` 复用完整的 CLI v1 适配器运行时（`HnfnScnAdapter` + `run_cli`）、并行提取/重建工作函数、三项过滤验证门槛（`verify_scn_filter`：明文 Adler-32、`PSB\0` 与 `SceneText`）及内置字体成员只读检查（`inspect_font_members`）。适配器只需提供经核验的过滤器构造与插件匹配条件，并可按需挂接仅在译文构建路径生效的字体或辅助成员编辑回调。[hnfn SCN 运行时](../../adapters/kirikiri/xp3_hnfn_scn.py)

带 `yuz:` 名称段、使用随附 RiddleCxCrypt 配置的 XP3 可用 `xp3-yuz-cx` 读取具名 SCN。适配器提供已确认的卷加载顺序和提取函数后，`patch_scene_volumes` 可按本次译文定位并追加受影响的场景，回读译文和保留字段，核对原封包字节、索引和名称表。位置失效时返回完整处理路径。涉及同卷内的字体或其他资源改写时，由适配器统一重建和校验该卷。[场景读取接口](../../adapters/kirikiri/xp3_yuz.py) · [局部回填接口](../../adapters/kirikiri/xp3_yuz_patch.py)

含 `sen:` 名称段且索引指针位于偏移 32 的 XP3 v2 采用追加式回填时，普通补丁校验可用 `xp3-sen-readback` 检查最终归档。适配器提供原卷和成品的索引读取器，以及构建时已核验译文和保留字段的成员明文摘要。组件只解码修改成员，并检查成品有效索引、名称表、追加区间和原卷字节。卷加载顺序及伴随文件仍由适配器校验。[追加式归档校验接口](../../adapters/kirikiri/xp3_sen_readback.py)

Hxv4 认证 XP3 配合 PSB `.scn`（含直接 `PSB\0` 与 `mdf\0` 外壳）时，可用 `xp3-hxv4-scn` 的 `Hxv4ScnAdapter` 和 `run_cli` 复用 CLI v1 运行时。宿主仅提供文件头时，适配器按需请求 XP3 索引片段。目录有多个 EXE 时，在 `resourcePatterns` 中明确选择已确认的主程序和脚本卷。多个 Hxv4 卷同时匹配时，用 `script_archives` 指定已确认的脚本卷。提取阶段使用完整资源核验并并行解析场景。附加资源修改应先核对当前游戏的目标成员和适用条件，再应用修改。[Hxv4 SCN 运行时](../../adapters/kirikiri/xp3_hxv4_scn.py)

运行时支持多卷、多目录并行重建及 `write_flat_patch` 扁平 `patch.xp3` 校验。单卷替换、场景选项仅含 `allow_partial` 且无需额外修改封包或生成伴随文件时，适配器通过 `patchLocationsVersion=1` 接收局部回填位置。所选场景使用 MDF 外壳或位置失效时转入完整处理。自定义适配器可直接调用 `xp3_hxv4_patch.patch_scene_archive` 只解析选中的场景，回读修改后的场景并核对原卷字节与索引。[Hxv4 局部回填接口](../../adapters/kirikiri/xp3_hxv4_patch.py)

`xp3-member-index` 的 `inspect_index` 只读取有界 XP3 索引，统计顶层与 File 子记录、名称字段布局及保护标志。陌生布局可先复用统计结果识别辅助记录，再结合实际成员确定解析路径。`read_index_data` 和 `iter_records` 供分析脚本逐条遍历原始索引记录，未知记录的标记、字节及相对偏移可原样保留。[索引诊断接口](../../adapters/kirikiri/xp3_member_index.py)

排查缺字时，`list_members` 可以按通配符搜索索引中的字体、注册脚本和配置。按游戏的注册关系找到该样式实际使用的字体，用试译或全量译文检查字符覆盖。成员名称只用于定位，读取和回填仍使用该封包已验证的过滤器。

CP932 码位映射以十进制码位为键、Unicode 字符为值。调用 `glyph_plan` 时一次传入全补丁要输出的文本、需保留的原文及已有映射。助手对大批文本分别提取两组字符，统一规划槽位。`glyph_encode` 使用同一份映射分批编码长列表，按输入顺序返回每条文本的结果。分批会增加原生工具的启动次数，降低单次请求的内存峰值。复提通过后仍须确认运行时按同一路径读到字形。[编码助手](../../adapters/components/gamel10n_host.py) · [VNTextProxy 准备](components/vntextproxy-runtime.md)

使用 SJIS 隧道且游戏自带字库或字形缓存时，`sjis-tunnel` 的 `probeCall` 可用一句试译核对扩展字的首尾字节。已有补丁可传入实际的 `sjis_ext.bin`。输入当前取字路径已确认的码位边界后，探针会列出范围外的字。例如字库仅接受尾字节 0x40–0xFC 时，即使首字节范围未知，也能检出尾字节小于 0x40 的扩展字。边界未知时，返回的代表字可用于实机试译。落在范围内的字仍需确认槽内有对应字形。MED 双平面字形缓存可用 `med-font-cache` 组件，通过已暂存的字库和关联脚本卷确认取字范围。

探针会优先使用调用者明确提供的实际取字范围。省略范围时，它可从已暂存资源识别已知字库布局，并在 `cacheEvidence` 中报告范围的来源。目前支持带同目录 MDE0 脚本包的 MED 双层固定字格缓存，按字格尺寸、层数和槽位数核对文件大小。越界表示该字库无法读取这些字节对。若台词使用另一条显示路径，应单独核实；未知布局仍返回代表字供试译。

## KAG 标签显示字段

当 KS 把可见文字放在自定义标签里时，可在适配器中用 `kirikiri-kag-fields` 登记标签名、属性名和文本类型。例如，确认某个选项宏使用 `text` 显示文字、使用 `storage` 跳转后，只登记其 `text`。组件处理单行静态属性，普通对白、脚本编码和封包沿用对应的读写器。[字段接口](../../adapters/kirikiri/kirikiri_kag_fields.py)

同时回填普通对白和标签时，对同一份原脚本分别取区间。每个属性由一个读写器负责，使用 `field.render(translation)` 生成带引号和转义的替换值，然后按原文位置从后往前写入。单独修改属性可以直接用 `replace_fields`。译文 ID 沿用适配器原有的定位方式。[KAG 场景语法](../../crates/engines/references/Kirikiri_ecosystem.md)

## SCN 文本语义

`kirikiri-scn-text` 处理已解密、无嵌入资源的 PSB v2/v3 SCN，按原树位置定位显示字段。混合资源卷可用 `SceneText.try_open(data)` 一次解析并提取场景；合法非场景返回 `None`，损坏的输入仍会报错。已确定类型的场景可直接用 `SceneText(data)`。提取时用 `tokens(text)` 填写 `protectedTokens`，让试译保留换行转义和场景控制。用 `verify` 检查原字节往返及中文复提。部分回填会保留未确认的结构，组件记录跳过的字段。[SCN 接口](../../adapters/kirikiri/kirikiri_scn_text.py)

适配器在大量独立场景的编解码上耗时明显时，可用 `kirikiri-scn-parallel` 并行提取、复提和构建。构建时按卷和成员分组译文，仅解码选中的场景。将场景字节、按语义路径索引的译文和提取时的解析选项交给 `build_scene_task`，按卷和成员合并已修改的结果。[并行处理接口](../../adapters/kirikiri/kirikiri_scn_parallel.py)

每个 CPython 3.14 子解释器独立导入处理函数。适配器有自定义控制规则时，将自己模块中的包装函数传给 `map_scene_tasks`，在导入该模块时或在函数内装配规则，并在提取和回填中复用同一规则。运行时选择的规则参数可随任务传入。

预取窗口是工作线程数的两倍，让队首场景较慢时其余线程能继续做后续场景。结果按输入顺序交付，窗口内解码输入的预算为 32 MiB。超出预算的单个场景独占提交。单项任务、单核运行或缺少子解释器时串行执行。

`kirikiri-tft` 可为 Unicode TFT v1 追加 BMP 缺字并保留原有字形。Windows 可通过 GDI 生成字形，Linux 和 macOS 可使用宿主的 FreeType 工具。字体绑定和加载路径须用游戏试译确认。[TFT 接口](../../adapters/kirikiri/kirikiri_tft.py)

## 字体与启动器

`kirikiri-addfont` 提供 KiriKiri 2 官方 32 位字体注册插件和随附许可。适用于需要加载 EXE 旁字体文件的游戏。适配器选定对白初始化位置，注册成功后再使用新字体；加载失败时保留原版字体继续启动。已有同名插件的游戏应先核对其接口和版本。[运行时字体参考](../../crates/engines/references/Kirikiri_text_encoding.md) · [上游来源与许可](../../third_party/krkr2-addfont/README.md)

`kirikiri-puppet-dialogue-font` 识别 PuppetEngine 中以 MS Gothic 为默认字体、子图层继承字体的 CP932 对白脚本。简体译文需要回退时，组件将对白层的字体固定为微软雅黑的英文与本地化名称，沿用该层的字号和字重。适配器按实际加载顺序选择成员，并从生成的归档回读核对。[对白字体接口](../../adapters/kirikiri/kirikiri_puppet_font.py)

### 位图字库补字

定宽全角字格可用 `bitmap-font` 按原版样式补字。每种受影响的样式从当前游戏的原字库取一组共同汉字，兼顾疏密不同的笔画。用字符作键，保留原字格的留白，按行存放宽 × 高个前景覆盖字节（0–255，0 为背景）。有效样本超过 32 个时，组件按墨量分布选取 32 个字。同组在一次构建里只需校准一次。复用适配器时重新读取当前原字格，避免沿用其他游戏的字号或字重。

候选字体使用已获许可的文件。也可以在 `copy_adapter_components(ids=["bitmap-font"])` 中指定与 `sfnt-patch-font` 相同的 `sourceBundle`，每次复制一套固定字体及对应的 OFL 许可。只准备与原版风格相符的候选。下面的示例假设已复制 `NotoSansSC` 和 `NotoSerifSC`。

```python
from tools.bitmap_font import calibrate, render_cells

fonts = [
    {"file": adapter_directory / "tools/NotoSansSC-VF.ttf", "face": "Noto Sans SC"},
    {"file": adapter_directory / "tools/NotoSerifSC-VF.ttf", "face": "Noto Serif SC"},
]
paths = request.get("toolPaths")
fit = calibrate(width, height, original_cells, fonts, required="汉译简体", tool_paths=paths)
if fit["style"] is not None:
    cells = render_cells(width, height, missing_chars, fonts, fit["style"], tool_paths=paths)
```

`required` 是固定的目标语言代表字，供试译和全量构建选择同一方案。组件按同字的字面、墨量和灰度分布比较候选。结果 `style` 包含字体下标、em 像素字号、字重、相对居中的偏移和灰度曲线。Windows 比较常规和粗体，Linux 和 macOS 使用所选字体面的默认轴值，可用 `faceIndex` 指定 TTC 面。排除空白和重复占位后不足四个不同原字、或没有可用候选时，`style` 为 `None`。根据 `reason` 和 `rejected` 补充样本或更换候选，也可保留可用的回退方案并安排混排试译。

正式构建只把实际缺字交给 `render_cells`，沿用校准时的字体顺序和渲染环境。结果按字符返回完整的 0–255 灰度字格。缺字、可见字符空白或越界会报错。适配器负责字槽选择、描边、格式转换和写回。[校准与补字接口](../../adapters/components/bitmap_font.py)

组件的 `probeCall` 默认检查单个字体的代表字度量。传入 `operation="calibrate"`、`width`、`height`、`fonts`、`samples` 和可选的 `required`、`toolPaths` 可试算样式。JSON 中的 `samples` 将字符映射到 base64 编码的完整字格，解包脚本可直接把原始字节传给 `calibrate`。

需要按基线定位、使用变宽字形或自定义布局时，Windows 可用 `GdiRenderer`，Linux 和 macOS 使用 `FileRenderer`，传入字体文件、TTC 面索引、em 像素字号及宿主的 `toolPaths`。每个字返回逐行排列的 0–64 灰度像素及度量。相对绘制起点和基线，左上角位于 `(pen_x + origin_x, baseline_y - origin_y)`。[渲染接口](../../adapters/components/bitmap_renderer.py)

写回验证时，另取几个未参与校准的原字，在内存或临时副本上用实际补字流程重绘。从原资源和写回资源解出同一个字，按游戏的绘制原点放到等大的字格，保留留白和字形偏移。正式补字保留原字形，用原字与补字混排的试译句做实机确认。

适配器可在 `src/bitmap_font_samples.py` 提供 `sample_cells(request)`。宿主在自动适配完整验收通过后独立调用，按样式接收最多四组样本。`request` 包含只读资源 `resourcePaths`（相对文件名到 Python `Path`）、适配器目录 `adapterDirectory`（`Path`）、`buildHints`、`targetLanguage` 和 `toolPaths`。每组返回样式名、字格宽高及 4–16 个共同字的前景字节对，格式与校准时相同。

```python
def sample_cells(request):
    for name, w, h, original, written in redraw_samples(request):
        yield name, w, h, {ch: (original[ch], written[ch]) for ch in written}
```

`redraw_samples` 由适配器按格式实现。使用[已支持的 ESC-ARC2 图集写入器](../../adapters/escude/bitmap_font_samples.py)时，宿主可直接抽样。宿主过滤空白和重复占位字，每组至少四个有效字时返回 `bitmapFontStyle.styles`，包含样本数、重绘相对原字的字面宽高比、墨量比、可测的横竖笔宽比及重心偏移中位数（像素，向右、向下为正）。`deviations` 标出多个字一致偏离的指标。没有结果表示未取得可用对照。该抽查不验证游戏实际选字和显示效果。

单字或描边需要细查时，工作区探针可调用 `work.bitmap_font_calibration.compare_bitmap_cells(width, height, original, rebuilt)`。能单独解出描边时，另传 `original_outline`、`rebuilt_outline`，检查描边相对正文的偏移变化。

### 字体选择与启动

优先使用覆盖所需字符的原字体。替换时核对实际选中的 face、字宽和基线，按游戏使用的字体创建方式比较，最后在游戏内确认换行和布局。[字体诊断入口](../../adapters/components/windows_font_metrics.py)

对白、姓名和菜单可以分别选字。向 `windows-font-metrics` 传入实际字号和字重，在 `text` 开头放入“日月中田木山川口”等共同汉字。`rasterMode` 可选 `gray8`（灰度）或 `mono`（黑白）。组件比较墨量、横竖笔宽、视觉重心和字宽，对覆盖样本且有足够共同汉字的候选排序。Windows 上两种模式都测量 GDI 生成的字形。Linux 和 macOS 记录显式字体文件、缺字和负 LOGFONT 高度对应的 em 像素度量；没有字体文件的 Windows 字体请求会标记为待验证。使用内置点阵或图集的游戏还需对照原字形。试译与全量沿用同一字体策略，各自核对实际译文覆盖。游戏内可用原字与缺字混排的短句检查笔画，用接近框宽的长句检查换行。

需要随补丁分发独立 TTF/OTF 时，`sfnt-patch-font` 可选用现有字体，也可通过 `sourceBundle` 按需取得可变 TTF（`NotoSansSC`、`NotoSerifSC`）或静态简体黑体 OTF（`NotoSansCJKsc-Regular` 为 400，`NotoSansCJKsc-Medium` 为 500）。宿主按固定哈希校验字体和对应的 OFL 许可，将两者登记为构建输入。适配器负责将字体用于游戏实际选择的样式，并在补丁中附上许可。

`inspect_font_coverage` 和补丁字体探针的 `defaultWeight` 优先取文件的 `wght` 轴默认值，同时给出 `weightRange`。没有该轴时使用字体声明的静态字重。直接嵌入字体、引擎沿用文件默认值时，按原字体的默认字重挑选兼容的候选。探针的 `requestedWeight` 只表示 GDI 测量时请求的字重，`derive` 重命名时保留文件的默认字重。

比较外观时，用组件的 `probeCall` 传入候选字体、独立家族名、原版字号和字重，以及包含共同汉字和真实译文的样本。`written` 表示通过样本覆盖和 GDI 名称检查后写入了工作副本。用 `comparison.ink` 核对笔画和墨量，基线、字宽另见 `comparison`。正式构建可复用相同参数，用 `coverage(font, texts)` 对该样式的全部最终文本按字符去重查缺字。[补丁字体接口](../../adapters/components/patch_font.py)

- 游戏通过普通导入调用 GDI32 绘制单字描边/位图缓存（如 `BeginPath` + `TextOutA`）或需要保留原 `lfWeight` 时，可用 `gdi-text-bridge` 解码 `sjis_ext.bin` 并替换私有字体，避免 VNTextProxy 的比例坐标改写与字重丢失。[GDI 文本桥接](components/gdi-text-bridge.md)
- 游戏使用 GDI+ 时，可用 `windows-font-metrics` 的 `renderer: "gdiplus"` 对比 GDI、GDI+ 与私有字体集合。[GDI+ 字体桥接](components/gdiplus-font-bridge.md)
- QLIE 和 System4 使用各自已确认的字体结构与运行条件。[QLIE 字体与启动](engines/qlie-filepack3-systemfont.md) · [System4 FNL 补字](engines/system4-ain14-msg1-fnl.md)
