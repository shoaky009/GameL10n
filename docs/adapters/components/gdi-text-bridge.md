# GDI 文本与私有字体桥接

适用于 Windows x86 游戏通过普通导入调用 `GDI32.dll` 进行字体创建、字形查询或文本绘制的情况。组件解码 `sjis_ext.bin`（与 `sjis-tunnel` 一致）及 CP932 并转发至 GDI `*W` 入口，**不改写 `TextOutA` / `ExtTextOutA` 的 `(x, y)` 坐标**，且在替换私有字体时**默认保留游戏请求的原始 `lfWeight`**（如 `FW_BOLD=700`）。[VNTextProxy 运行文件](vntextproxy-runtime.md) · [字体诊断](../components.md#字体与启动器)

## 适用场景

- 游戏经 `TextOutA`（如 `BeginPath → TextOutA → EndPath → StrokeAndFillPath` 超采样描边或单字位图缓存）逐字渲染到小画布，使用官方 VNTextProxy v0.0.41 会因 `AdaptRenderArgs` 比例坐标改写导致部分字符画到画布外、留下空白空位。
- 游戏请求粗体（`lfWeight=700`）并搭配可变字体或需要保留字重变化，而 VNTextProxy 自定义字体路径会固定降为 `FW_NORMAL(400)`。
- 游戏仅依赖普通 `GDI32.dll` 导入，希望通过导入表重定向保留原 EXE 名、IAT 地址与 ASLR，避免 `winmm.dll` / `d3d9.dll` 旁加载与转区工具钩子顺序冲突。

## 接入

用 `copy_adapter_components(ids=["gdi-text-bridge"])` 复制组件。向 `gdi_text_bridge.py` 发送 `inspect` 请求得到 `GDI32.dll` 普通导入清单与原 EXE 哈希，核对实际调用链后显式选择需要重定向的入口并调用 `prepare`。

```json
{
  "operation": "prepare",
  "input": "resources/GAME_SYS.EXE",
  "expectedSha256": "inspect 返回的 sha256",
  "relativePath": "GAME_SYS.EXE",
  "functions": ["CreateFontIndirectA", "TextOutA", "ExtTextOutA", "GetGlyphOutlineA"],
  "mapping": "sjis_ext.bin",
  "fontFile": "work/Patch Sans.ttf",
  "fontFace": "Patch Sans",
  "matchFace": "",
  "weight": 0,
  "outputDirectory": "work/gdi-bridge"
}
```

将返回清单中的原名 EXE、`GameL10n.GdiBridge.dll`、`GameL10n.GdiBridge.ini`、`GameL10n.GdiBridge.LICENSE` 和可选私有字体一并纳入补丁；`sjis_ext.bin` 仍由适配器通过 `sjis-tunnel` 生成到 EXE 同目录，字体许可另行随补丁附带。

安装完整的 GDI 桥接补丁时，如果同目录的官方 VNTextProxy `winmm.dll` 由本项目安装补丁时新增，且文件哈希仍与安装记录一致，安装器会移除它。文件后来发生改动时，安装器会报告冲突，供用户检查后重试。

支持重定向的 `GDI32.dll` 入口：`CreateFontA`、`CreateFontIndirectA`、`CreateFontW`、`CreateFontIndirectW`、`TextOutA`、`ExtTextOutA`、`GetGlyphOutlineA`、`GetTextExtentPointA`、`GetTextExtentPoint32A`、`GetTextExtentExPointA`。`matchFace` 留空表示替换全部创建字体；`weight` 为 `0` 表示保留原字重。不支持动态/延迟导入、签名/CLR 程序、x64、Direct2D 或 GDI+。[组件实现](../../../adapters/components/shared/gdi_text_bridge.py) · [Windows 桥接实现](../../../tools/GameL10n.GdiBridge)

## 构建

需要 MSVC、Windows SDK 和 `i686-pc-windows-msvc` Rust 目标。运行 `./scripts/build-gdibridge.ps1 -Test`，产物在 `target/runtime/adapter-components`。[工具准备](../../development.md#工具准备)
