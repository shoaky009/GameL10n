# Linux 和 macOS 字形检查与渲染

`gamel10n-glyph-rasterizer` 是独立命令行工具。它通过 FreeType 打开指定的 TTF、OTF 或 TTC 字体面，检查字符覆盖并生成可写入游戏字库的位图。字体集合用从 0 开始的 `faceIndex` 选面，默认选第 0 面。可变字体使用默认轴值。游戏实际加载的字体和字号由适配器确定。

## 构建与运行

需要 Rust 1.92 或更新版本、C 工具链与 zlib 开发文件。Debian / Ubuntu 可安装 `build-essential zlib1g-dev`，macOS 可使用 Xcode Command Line Tools。FreeType 与 libpng 编译进工具，可直接使用发行包中的程序。从仓库根目录运行以下命令即可构建并检查示例字体。

```sh
cargo build --release --locked --manifest-path tools/GameL10n.GlyphRasterizer/Cargo.toml \
  --target-dir target/glyph-rasterizer
target/glyph-rasterizer/release/gamel10n-glyph-rasterizer <<'JSON'
{"operation":"coverage","fontPath":"tools/GameL10n.GlyphRasterizer/tests/fixtures/fixture.ttf","text":"中文"}
JSON
```

示例输出为 `{"missing":"文"}`。每次调用从标准输入读取一个 UTF-8 JSON 对象。成功时向标准输出写入一个 JSON 对象。失败时向标准错误写入原因，并以非零状态退出。

在同一台主机上运行以下命令，可以检查字体集合选面，以及生成的灰度和单色字形写入 TFT、FNL 字库后的回读结果。

```sh
./scripts/run-dev.sh python3 tools/GameL10n.GlyphRasterizer/tests/bitmap_roundtrip.py \
  target/glyph-rasterizer/release/gamel10n-glyph-rasterizer
```

## 接口

各操作均需要 `fontPath`，可选 `faceIndex`。所有字符都使用同一个字体面。

| 操作 | 输入 | 输出 |
| --- | --- | --- |
| `face` | 字体文件和可选字体面索引 | `family`、`count`、`bold`、`italic` 描述字体文件中的当前面与集合数量。 |
| `face` | 字体文件和可选面索引 | 所选面的 `family`、`bold`、`italic` 及集合面数 `count`。 |
| `coverage` | `text` 字符串 | `missing` 列出没有 Unicode 字形映射的字符，按首次出现顺序去重。空格也按映射检查。 |
| `rasterize` | `text` 和 `pixelSize`（1–1024，每 em 的像素数） | `glyphs` 按首次出现顺序返回每个字符的 `character`、`width`、`height`、`originX`、`originY`、`advanceX` 和 Base64 编码的 `pixels`。 |
| `render_glyphs` | `glyphs` 数组，每项含单个 BMP 字符 `character`、目标字槽的 `width` 和 `height`（各 1–512）及 Base64 编码的参考位图 `reference` | `values` 按输入顺序返回单色位图的 Base64 字符串。每项使用自己的参考位图，同一字符可对应不同字槽。 |

灰度位图从上到下逐行排列，每像素一字节，0 为透明、64 为全覆盖，行末无填充。相对绘制起点和基线，左上角为 `(penX + originX, baselineY - originY)`。绘制后将起点向右移动 `advanceX` 像素。空格可以没有像素，同时保留推进宽度。请求渲染缺字会使整批失败。

单色字槽使用 System4 FNL 的布局。每行从最高位到最低位存放像素，向 4 字节对齐，最下方的行在前。工具按字槽宽度取 em 像素字号，将字形按原比例缩放并居中放入参考位图的着墨边界。参考字形或目标字形无可见像素时会报错。

单次请求最多 8 MiB。两种渲染操作每批最多 4096 项，输出位图在 Base64 编码前合计最多 16 MiB。较大字库可按批次调用。

Python 位图组件通过 `toolPaths.glyphRasterizer` 调用宿主工具。KiriKiri TFT 的 `FileRenderer` 接受字体文件、字体面索引和 em 像素高度，可批量补齐缺字。System4 FNL 和 QLIE 使用 `toolPaths.glyphFont` 提供的 OFL 字体；参考字槽决定着墨边界。文件中的字形度量可在非 Windows 主机核对，LOGFONT 的实际选面、样式合成及 GDI/GDI+ 运行结果需要 Windows 环境。
