# 开发与构建

Windows 发行包使用 Rust 1.92 或更新版本、MSVC C++ 工具和 Windows SDK。构建 VNTextPatch NativeAOT 还需要 .NET 10 SDK。便携 Python 由项目脚本准备。

## 构建与打包

```powershell
./scripts/publish.ps1
```

打包脚本准备运行工具并生成 `artifacts/GameL10n`。用 `-Configuration Debug` 生成含诊断 CLI 的 `artifacts/GameL10n-debug`。重复打包会刷新运行依赖，个人文件或应用数据应放在发行目录之外。

Linux 和 macOS 可从仓库根目录生成当前架构的桌面归档。

```sh
./scripts/run-dev.sh python3 scripts/publish_unix.py
```

归档在 `artifacts/` 下。Linux 解压后运行 `GameL10n/GameL10n`，macOS 解压后打开 `GameL10n.app`。两种归档都含诊断命令 `GameL10n.Cli`。Linux 桌面构建还需 pkg-config 和 Fontconfig 开发库，运行文件选择器需要桌面提供 XDG Desktop Portal。macOS 包采用本地签名。[桌面打包流程](../.github/workflows/desktop-packages.yml)

分发时保留完整程序目录、许可证和第三方声明，并按 GPLv3 提供对应源码与构建脚本。[许可声明](../THIRD-PARTY-NOTICES.md) · [免责声明](../DISCLAIMER.md)

## 工具准备

```powershell
./scripts/prepare-tools.ps1
```

开发工具保存在 `target/runtime/`，发布后位于程序目录的 `tools/`。找不到 .NET SDK 时可通过 `-Dotnet` 指定 `dotnet.exe`。已有固定版本的本地 Python 归档可传给 `prepare-python.ps1 -ArchivePath`。[工具准备脚本](../scripts/prepare-tools.ps1)

### Linux 和 macOS 宿主组件

构建需要 Rust 1.92 或更新版本、Python 3、.NET 10 SDK 和 C 工具链。Linux 还需要 Clang 和 zlib 开发文件；macOS 可使用 Xcode Command Line Tools。字形工具在构建时静态链接 FreeType 与 libpng。以下命令准备当前宿主架构的解析器、Capstone、CPython、字形工具和凭据工具，并安装固定的引擎资料与字库。

```sh
./scripts/run-dev.sh python3 scripts/prepare_tools.py
cargo test -p gamel10n-core --test kirikiri_smil_workflow --locked
```

Linux 使用 glibc，Linux 和 macOS 均按 x86_64 或 arm64 选择依赖。工具位于 `target/runtime/`。可通过 `--dotnet /path/to/dotnet` 选择 SDK。制作 Windows 游戏专用补丁时，可通过 `--game-components <adapter-components目录>` 显式附带 Windows 构建提供的 QLIE、FontBridge 和配套 KiriKiri 素材。

记住 API 密钥需要已解锁的 macOS 登录钥匙串或 Linux Secret Service。设置中保存经账户密钥加密的值，仅会话模式可在没有钥匙串的主机使用。Windows 保留 DPAPI。AppContainer 隔离仅在 Windows 可用，其他宿主默认关闭。

Unix 可用 `GAMEL10N_SIMSUN_FONT` 指定由游戏使用的宋体 TTF/TTC 文件，以检查 Siglus 普通对白的字形覆盖。位图字库生成使用随工具准备的 Noto Serif SC。[字形检查与渲染](adapters/components/glyph-rasterizer.md)

## 更新引擎参考库

```powershell
python scripts/sync_engine_references.py
```

此命令从 `crates/engines/references/adaptation-sources.json` 集中查询主引用和补充引用的上游 Git 提交或 PyPI 版本。发现更新时，在 `target/reference-updates/` 准备固定版本的 Git 对象、变更摘要或匹配现有平台的 PyPI wheel（核对 SHA-256），并生成版本清单。仅检查版本时加 `--check`。

维护时按实际使用方式同步变更：

- 仅引用上游源码的条目，核对引用路径和相关格式说明后更新固定链接。GalTransl 内嵌的第三方登记保留其原始来源版本。
- msg-tool 使用上游 README 和许可证，`third_party/msg-tool` 中的兼容样本另有来源声明。
- VNTextPatch 同步 `third_party/VNTextPatch` 所使用的解析器和辅助类，按 `NOTICE.md` 保留 GameL10n 的修改，并重建 NativeAOT 工具。
- GalTransl 更新固定上游提交和源归档摘要，再用 `scripts/package_galtransl.py` 生成共享库，核对适配器测试和新库哈希。
- SiglusSSU 更新固定 wheel 和 Python 协议适配后，运行 `python scripts/package_siglus.py` 生成共享库及版本清单，保留旧适配器正在引用的库版本。

完成依赖更新后运行相关解析器及参考资料查询测试，并通过工具准备和正式打包生成可运行的发行产物。

## 检查

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --locked
./scripts/run-dev.cmd .\target\runtime\python\python.exe -I -X utf8 -m unittest discover -s crates/engines/python -p 'test_*.py'
```

从仓库运行 `cargo test`、`cargo run` 和 `cargo bench` 时，程序和子进程的临时文件位于 `target/tmp/`。直接运行 Python 测试或调试工具时，使用同一个开发入口 `scripts/run-dev.cmd`（Unix 下为 `scripts/run-dev.sh`）。项目数据仍使用指定的保存位置。

Windows 上的适配输入测试会检查 AppContainer 内 Python 子进程的只读资源访问。在交互式桌面会话运行时，同一测试还验证 VNTextPatch 子进程的提取、回填和校验。

独立原生工具使用对应的 Cargo 清单。[PR 检查](../.github/workflows/ci.yml)

### 资源静态验证

```powershell
cargo run -p gamel10n-core -- tool ./request.json
cargo run -p gamel10n-core -- --data-directory 'D:\GameL10n Data' audit
```

`tool` 执行适配器协议请求，`audit` 只读核对已有项目与提取缓存。更多命令见 `cargo run -p gamel10n-core -- --help`。

## GitHub 发布

在 [CHANGELOG.md](../CHANGELOG.md) 整理 `[X.Y.Z]` 的变更条目。提交后推送 `vX.Y.Z` 发布正式版，推送 `vX.Y.Z-rcN` 发布候选版。自动发布仅构建 Windows x64 ZIP。

如需补充其他平台的发行包，在 GitHub Actions 的 Release 工作流中选择 Run workflow，填写已有版本标签（例如 `v0.5.5`），并选择 Linux（x86_64 和 ARM64）、macOS（Apple Silicon）、Linux 和 macOS 或全部平台。构建使用指定标签的源码，产物上传至对应 GitHub Release。[发布流程](../.github/workflows/release.yml)
