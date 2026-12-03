# 开发与构建

Windows 发行包使用 Rust 1.92 或更新版本、MSVC C++ 工具和 Windows SDK。构建 VNTextPatch NativeAOT 还需要 .NET 10 SDK。便携 Python 由项目脚本准备。

## 构建与打包

```powershell
./scripts/publish.ps1
```

打包脚本准备运行工具并生成 `artifacts/GameL10n`。用 `-Configuration Debug` 生成含诊断 CLI 的 `artifacts/GameL10n-debug`。重复打包会刷新运行依赖，个人文件或应用数据应放在发行目录之外。

分发时保留完整程序目录、许可证和第三方声明，并按 GPLv3 提供对应源码与构建脚本。[许可声明](../THIRD-PARTY-NOTICES.md) · [免责声明](../DISCLAIMER.md)

## 工具准备

```powershell
./scripts/prepare-tools.ps1
```

开发工具保存在 `target/runtime/`，发布后位于程序目录的 `tools/`。找不到 .NET SDK 时可通过 `-Dotnet` 指定 `dotnet.exe`。已有固定版本的本地 Python 归档可传给 `prepare-python.ps1 -ArchivePath`。[工具准备脚本](../scripts/prepare-tools.ps1)

### Linux 和 macOS 宿主组件

构建需要 Rust 1.92 或更新版本、Python 3、.NET 10 SDK和 C 工具链。Linux 还需要 Clang 和 zlib 开发文件；macOS 可使用 Xcode Command Line Tools。字形工具在构建时静态链接 FreeType 与 libpng。以下命令准备当前宿主架构的解析器、Capstone、CPython、字形工具和凭据工具，并安装固定的引擎资料与字库。

```sh
./scripts/run-dev.sh python3 scripts/prepare_tools.py
cargo test -p gamel10n-core --test kirikiri_smil_workflow --locked
```

Linux 使用 glibc，Linux 和 macOS 均按 x86_64 或 arm64 选择依赖。工具位于 `target/runtime/`。可通过 `--dotnet /path/to/dotnet` 选择 SDK。Windows 游戏加载的 QLIE 启动器和 FontBridge 默认从经 SHA-256 校验的项目发行包提取。若修改了这些组件，在 Windows 运行 `prepare-tools.ps1`，通过 `--game-components <adapter-components目录>` 使用同一源码构建的文件。KiriKiri 的 addFont 从仓库随附的固定 DLL 安装。

记住 API 密钥需要已解锁的 macOS 登录钥匙串或 Linux Secret Service。设置中保存经账户密钥加密的值，仅会话模式可在没有钥匙串的主机使用。Windows 保留 DPAPI。AppContainer 隔离仅在 Windows 可用，其他宿主默认关闭。

Unix 可用 `GAMEL10N_SIMSUN_FONT` 指定由游戏使用的宋体 TTF/TTC 文件，以检查 Siglus 普通对白的字形覆盖。位图字库生成使用随工具准备的 Noto Serif SC。[字形检查与渲染](adapters/components/glyph-rasterizer.md)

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

在 [CHANGELOG.md](../CHANGELOG.md) 整理 `[X.Y.Z]` 的变更条目。提交后推送 `vX.Y.Z` 发布正式版，推送 `vX.Y.Z-rcN` 发布候选版。发布流程将变更条目和 Windows x64 ZIP 放到 GitHub Releases。[发布流程](../.github/workflows/release.yml)
