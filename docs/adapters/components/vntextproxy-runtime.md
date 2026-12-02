# VNTextProxy 运行文件准备

`vntextproxy-runtime` 准备固定的 VNTranslationTools 官方 x86 代理及许可。按游戏实际加载的 DLL 名称选择代理，使用前核对同名文件冲突。[固定版本与哈希](../../../adapters/components/shared/vntextproxy_runtime.py)

用 `copy_adapter_components(ids=["vntextproxy-runtime"])` 取得脚本。运行 `describe` 获取官方归档的 URL 和 SHA-256，再用 `prepare` 将选定的 DLL 提取到 `work/vntextproxy/`。

已有工作副本可直接交给宿主。例如，`copy_adapter_components(ids=["vntextproxy-runtime"], preparedAsset="work/vntextproxy/winmm.dll")` 会核对内置清单中的文件名和 SHA-256，并登记 `tools/winmm.dll` 和 `tools/VNTextProxy-LICENSE.txt`。构建补丁时从适配器的 `tools/` 目录复制这两个文件，连同当前译文的映射一起输出。

`sjis_ext.bin` 放在游戏 EXE 旁，使用 `sjis-tunnel` 为译文及保留原文规划映射。代理在 EXE 目录按 TTF、TTC、OTF 顺序取首个匹配文件，以文件名首个点之前的部分请求 face。可用 `sfnt-patch-font` 生成同名的独立字体并用真实译句核对覆盖，已有同类文件时还要核对实际加载顺序。

对白经 GDI 绘制时，首次试译前可用本组件的 `probeCall` 检查一句包含隧道扩展字的译文。尚无译文时，用目标语言的代表性短句。探针使用对白的字体请求，返回实际选中的字体和缺字。若原字体只能覆盖句中部分文字，系统回退可能让相邻字的笔画粗细不一。可在同一次调用中比较同风格候选的覆盖、笔宽和字宽，选择覆盖整句且接近原版的字体，按代理的命名规则随补丁提供字体和许可。试译时用同一句确认游戏实际选用的字体与换行。

代理支持相应的 GDI 和 Direct2D 路径。v0.0.41 的 GDI 入口包括 `CreateFontIndirectA/W`、`TextOutA` 和 `GetGlyphOutlineA`。遇到直接读取位图字库的游戏，需核对台词实际经过的取字路径。GDI+ 字体创建需独立验证。实际旁加载、字形、排版和转区均通过游戏试译确认。[固定版本的 GDI 入口](https://github.com/arcusmaximus/VNTranslationTools/blob/36fbe909d02f2e9bb187443e03e2df595f56bfec/VNTextProxy/GdiProportionalizer.cpp#L5-L22) · [字体诊断](../components.md#字体与启动器) · [GDI+ 字体桥接](gdiplus-font-bridge.md)
