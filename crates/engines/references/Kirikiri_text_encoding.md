# KiriKiri 脚本编码与运行时字体

## KS/SOC 解析复用

内置 KirikiriKsScript 读取 CP932 或带 BOM 的 UTF-8/UTF-16，修改后写 UTF-16。
这是现有解析器的能力，不是对任意游戏运行时的兼容声明。
先用 try_builtin_adapter 试验代表性解包脚本；可用时用 copy_adapter 复用。
姓名标签或特定脚本语法有缺口时，仅修改该层，不因容器失败重写全部解析和编码。
TJS2100 是编译脚本，普通 .tjs 源码不能直接套该格式。

## 独立确认运行编码

KiriKiri 2 的 `trunk` 和 `2.32stable` 使用同一份原生文本流实现。普通脚本以 `FF FE` 开头时直接读取 UTF-16LE，普通无 BOM 文本走窄字符转换。这给使用原生文本流的 KS/TJS 提供了有源码依据的回填编码。游戏若自带脚本读取器、UTF-8 插件，或使用 KiriKiri Z，应按实际读取入口确认。[KiriKiri 2 文本流](https://github.com/krkrz/krkr2/blob/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/trunk/kirikiri2/src/core/base/TextStream.cpp#L83-L158)

优先检查游戏支持的 Unicode、编码设置及既有文本加载实现。
从脚本文件读取沿实际缓冲和调用关系确认解码分支；缺少某个字符串、BOM 常量或特定 cmp 指令，不能排除相同逻辑的其他实现。
PE 中出现 MultiByteToWideChar/GetACP，不代表所有 KS/TJS 都按当前宿主 ACP 解码。
若确需代码页或字体适配，必须接入游戏实际使用的路径，再声明未完成的运行检查。
在同一文件混写 CP932 原文和 CP936 译文，添加仅由适配器读取的注释标记，只建立了自己的重提取格式；没有给游戏增加解码支持。

## 字体覆盖与个别字重叠

对于使用官方 32 位 KiriKiri 2 插件接口的游戏，按需复制 `kirikiri-addfont`。其中 `register_expression(font_filename)` 生成用于启动脚本的 TJS 布尔表达式。适配器在已确认的初始化位置调用一次，保留结果供对白样式及读档恢复使用。随补丁提供的字体还需核对译文字形覆盖和该字体的许可。

在 KAG 的启动脚本里注册随补丁提供的字体时，先核对调用当时的存储目录和已经添加的搜索路径。KiriKiri 2 的 `TVPGetPlacedPath` 先查当前存储位置，再按文件名查自动路径表。当前目录可以是 `data.xp3>`。字体放在 EXE 旁时，可沿用原版 KAG 的 `System.exePath + 文件名` 写法。字体放在包内时，使用能解析到该成员的存储名。上游 `addFont.dll` 的 `System.addFont` 找不到文件可返回 void，注册失败可返回 0，正数表示注册的字体数。加载可选插件或注册字体失败时，沿用原字体继续启动，仅在注册成功后选用补丁家族。[引擎存储查找](https://github.com/krkrz/krkr2/blob/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/trunk/kirikiri2/src/core/base/StorageIntf.cpp#L1155-L1198) · [KAG 启动路径](https://github.com/krkrz/krkr2/blob/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/trunk/kag3/template/system/Initialize.tjs#L48-L66) · [字体注册与返回值](https://github.com/krkrz/krkr2/blob/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/trunk/kirikiri2/src/plugins/win32/addFont/main.cpp#L26-L115)

Unicode 脚本可读写不等于原日文字体覆盖中文。检查实际 userFace/defaultFace、System.addFont、mapPrerenderedFont 及 font/reset/restore 路径；先用 windows-font-metrics 在同高度/宽度/charset 下比较原字体和覆盖中文的候选字体。缺字时 getTextWidth 与 drawText 可能使用不同回退或度量，造成个别字重叠；需让测宽和绘制使用同一套已覆盖的字形。优先使用引擎已有字体配置或集中字体选择点，保留原字号、风格及正常日文/符号/ASCII；不要插空格、改译文、全局加 pitch、缩小全文或套 QLIE 专用度量。核对 chDefaultFace 等系统设置及读档恢复是否覆盖新配置，不删除用户存档；必要时只迁移已确认的原字体值。原文构建仍须逐字节一致；中文构建才按已确认条件修改字体配置，并独立核对配置已写入实际生效资源。预渲染字库/GDI 以外后端须单独检查；独立测量通过仍需试译确认游戏内排版。

对含 GameConfig.tjs 和 FlagsInitialize.tjs 的 XP3，暂存后的 fontAdvice 可定位 System.addFont 注册的内嵌字体与 deffont 选择的对白字体，并指出默认字体缺少的代表字。构建译文补丁时优先保留原字形并为缺字补充同风格字体；需要更换整套字体时核对未译原文的覆盖。实际使用的系统回退和玩家设置由实机确认。

对 Hxv4，若存档记录了当前对白字体，暂存原包和配套主程序后可获得所选字体项、内嵌字体文件与缺字样例。构建译文补丁时保留玩家的选项，在 `embfontlist.tjs` 的对应项核对文件和内部家族名；回读重建包确认同一项能覆盖译文。

inspect_adapter_component(id="windows-font-metrics") 后复制该组件，直接用 run_engine_python 运行 work/windows_font_metrics.py。
从实际归档仅提取所用字体和配置；不需解包媒体，也不为测字宽编写或编译 C#。
脚本适配器的成员列表可能仅含剧情。使用 `xp3-member-index` 的 `list_members` 在完整 XP3 索引中查找字体、注册表和配置，再用已确认的成员过滤器读取所选资源。别名需从对白配置和存档设置追到实际注册的文件与字重。组合字体按引擎已确认的回退顺序检查。
样本包含已知正常原文、中文试译中的独有简体字、标点和 ASCII；缺字检查不能只使用中日共有汉字。
返回的 selectedFace 可能是本地化别名，名字不同不直接等于替换；missingCount 则说明主字体确实缺少被测字形。
不要仅以“运行时未测试”代替处理已经证实的缺字；字体修复在 build 中确定性完成，不需每次生成补丁再调用模型。

### 首次试译的对白字体选择

Puppet SNR 若配有 `cメッセージ.tjs`，首次适配先复制 `kirikiri-puppet-dialogue-font`，对实际加载的原版成员调用 `supports`。命中时将所属 XP3 和剧情包一起纳入必需资源，按组件示例接入构建与回读。原版 MS Gothic 缺少简体译文字形时，组件在对白层最终的 `font.face` 绑定英文和本地化家族名，子图层继承同一字体。静态 GDI 笔画排名不能证明引擎选中了候选字体。

其他布局先从已知对白配置和现有成员索引定位字体。已定位时可一次核对现有译文的字符覆盖。线索不足且尚无显示异常时，记录代表句供试译确认。已发现缺字或收到显示反馈时，沿测宽与绘制路径核对实际字体、字号及候选字体笔画。历史记录若有独立样式，按其自身配置处理。

按名称换系统字体时，直启和转区启动的引擎可能识别同一家族的不同语言名称。根据项目启动方式和已有字体配置核对英文名与本地化名。需要兼容两种方式时，可在确认该版本支持逗号候选列表后合写（例如 `Microsoft YaHei,微软雅黑`）。CP932 编码的 TJS 字符串可用 Unicode 转义保留本地化名，例如 `"Microsoft YaHei,\x5fae\x8f6f\x96c5\x9ed1"`。Windows GDI 的选中结果只反映 GDI 测量环境，引擎内选用的字体可在试译时确认。

若换字体后字形仍相同，用原引擎按玩家的启动方式绘制同一句，保持字号、字重、描边和绘制路径一致，只切换字体名。将候选字体与不存在的字体名、已知生效且字形明显不同的字体分别对照。若已知字体能改变字形，而候选与不存在的字体名画出的字形相同，先排查字体回退。确认目标字体生效后，笔画仍偏细时再调字重。

## 最小验证闭环

选择短脚本及有姓名、选项、标签的样本，保留原始文件、条目名和相对路径。
无修改时核对原字节；修改后逐条核对预期译文、ID、位置及所有未修改项。
包含中文、ASCII 控制语法、日文及 ♪/・ 等符号，不能只比较文本数量和 ID 集合。
编码失败应返回具体失败，不能保留原文却计入成功回填。
XP3 重建必须重新读取索引，确认替换条目仍被登记、原有条目未丢失且内容正确。
覆盖关系以实际资源搜索路径和归档优先级确认，不能仅靠归档内完整名称相等判断同一脚本。
小样通过再执行完整 test_adapter。资源验收和游戏内启动、中文显示、字体及换行分别记录。
