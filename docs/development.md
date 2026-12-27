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

归档在 `artifacts/` 下。Linux 解压后运行 `GameL10n/GameL10n`，macOS 解压后打开 `GameL10n.app`。两种归档都含诊断命令 `GameL10n.Cli`。Linux 桌面构建还需 pkg-config 和 Fontconfig 开发库，运行文件选择器需要桌面提供 XDG Desktop Portal。macOS 打包时使用系统自带的 `sips` 和 `iconutil` 从[高清源图](../crates/desktop/assets/icon.png)生成应用图标，再对 `.app` 进行本地签名。[桌面打包流程](../.github/workflows/desktop-packages.yml)

分发时保留完整程序目录、许可证和第三方声明，并按 GPLv3 提供对应源码与构建脚本。[许可声明](../THIRD-PARTY-NOTICES.md) · [免责声明](../DISCLAIMER.md)

## 工具准备

```powershell
./scripts/prepare-tools.ps1
```

开发工具保存在 `target/runtime/`，发布后位于程序目录的 `tools/`。准备好工具后，在仓库根目录运行 `cargo run --locked -p gamel10n-desktop` 即可启动桌面端。找不到 .NET SDK 时可通过 `-Dotnet` 指定 `dotnet.exe`。已有固定版本的本地 Python 归档可传给 `prepare-python.ps1 -ArchivePath`。[工具准备脚本](../scripts/prepare-tools.ps1)

### Linux 和 macOS 宿主组件

构建需要 Rust 1.92 或更新版本、Python 3、.NET 10 SDK 和 C 工具链。Linux 还需要 Clang 和 zlib 开发文件；macOS 可使用 Xcode Command Line Tools。字形工具在构建时静态链接 FreeType 与 libpng。以下命令准备当前宿主架构的解析器、Capstone、CPython、字形工具和凭据工具，并安装固定的引擎资料与字库。

```sh
./scripts/run-dev.sh python3 scripts/prepare_tools.py
cargo test -p gamel10n-core --test kirikiri_smil_workflow --locked
```

Linux 使用 glibc，Linux 和 macOS 均按 x86_64 或 arm64 选择依赖。工具位于 `target/runtime/`。可通过 `--dotnet /path/to/dotnet` 选择 SDK。制作 Windows 游戏专用补丁时，可通过 `--game-components <adapter-components目录>` 显式附带 Windows 构建提供的 QLIE、FontBridge、GdiBridge 和配套 KiriKiri 素材。

记住 API 密钥需要已解锁的 macOS 登录钥匙串或 Linux Secret Service。设置中保存经账户密钥加密的值，仅会话模式可在没有钥匙串的主机使用。Windows 保留 DPAPI。AppContainer 隔离仅在 Windows 可用，其他宿主默认关闭。

Unix 可用 `GAMEL10N_SIMSUN_FONT` 指定由游戏使用的宋体 TTF/TTC 文件，以检查 Siglus 普通对白的字形覆盖。位图字库生成使用随工具准备的 Noto Serif SC。[字形检查与渲染](adapters/components/glyph-rasterizer.md)

## 更新引擎参考库

```powershell
python scripts/sync_engine_references.py
```

此命令集中查询 `crates/engines/references/adaptation-sources.json` 登记的主引用和补充引用。发现更新时，在 `target/reference-updates/` 生成 `versions.json`、固定版本的 Git 对象、变更摘要及候选目录。使用 `--check` 只查询版本。候选库的测试使用项目准备的便携 Python。

- 参考链接候选 `references.json` 列出通过上游路径检查的新版链接。msg-tool、SExtractor 和 KirikiriTools 的本地参考文件也会准备到候选目录。历史样本及内嵌来源记录保留各自的版本。
- GalTransl 候选包含经过 ZIP 资源适配和解析器契约测试的 `library.zip`、`pin.json`。上游修改影响共享组件或兼容补丁时，构建会报告需要调整的接口。
- SiglusSSU 候选包含核对 SHA-256 的 wheel、版本清单、带宿主适配的归档和 pin。打包时检查 ZIP 导入和上游补丁匹配。
- VNTextPatch 候选包含合并后的 `vendor/` 和 `merge-report.json`。审查冲突、增删的源文件和 GameL10n 本地修改后，将合并结果同步到 `third_party/VNTextPatch`，更新 `NOTICE.md` 与对应引用，再重建 NativeAOT 工具并运行解析器测试。

审查候选及相关格式说明后，可按登记的仓库名或 PyPI 包名应用参考文件和已构建的共享库。例如：

```powershell
python scripts/sync_engine_references.py --apply GalTransl/GalTransl-GalGameReverse-Skill
python scripts/sync_engine_references.py --apply siglus-ssu
python scripts/sync_engine_references.py --verify
```

发行包统一使用当前版本的 GalTransl、Siglus 和 VNTextPatch，更新共享库时替换旧归档。`--verify` 离线核对当前引用、wheel 和归档的摘要，CI 同样执行此检查。已有适配器和自动适配会话使用当前安装的共享工具，记录实际运行版本。升级后继续识别时重新验收受影响的结果。遇到不兼容的游戏，可使用“修复现有问题”或“重新识别”。完成依赖更新后运行相关解析器及参考资料查询测试，再通过正式打包生成可运行的发行产物。

## 检查

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --locked
./scripts/run-dev.cmd .\target\runtime\python\python.exe -I -X utf8 -m unittest discover -s crates/engines/python -p 'test_*.py'
```

从仓库运行 `cargo test`、`cargo run` 和 `cargo bench` 时，程序和子进程的临时文件位于 `target/tmp/`。直接运行 Python 测试或调试工具时，使用同一个开发入口 `scripts/run-dev.cmd`（Unix 下为 `scripts/run-dev.sh`）。项目数据仍使用指定的保存位置。

开发脚本在子进程的 `NO_PROXY` 列表中追加 `localhost`、`127.0.0.1` 和 `::1`，让本地模拟服务和桌面进程间通信直连。已有的代理例外会保留。

Windows 上的适配输入测试会检查 AppContainer 内 Python 子进程的只读资源访问。在交互式桌面会话运行时，同一测试还验证 VNTextPatch 子进程的提取、回填和校验。

独立原生工具使用对应的 Cargo 清单。[PR 检查](../.github/workflows/ci.yml)

### 资源静态验证

```powershell
cargo run -p gamel10n-core -- tool ./request.json
cargo run -p gamel10n-core -- --data-directory 'D:\GameL10n Data' audit
```

`tool` 执行适配器协议请求，`audit` 只读核对已有项目与提取缓存。更多命令见 `cargo run -p gamel10n-core -- --help`。

### 自动适配回放回归

```powershell
cargo test -p gamel10n-core --test adaptation_replay --locked
```

回放测试通过本地 SSE 模拟服务（支持 `ChatCompletions` 与 `Responses` 协议）和极简声明式剧本（`crates/core/tests/fixtures/adaptation_replay/*.json`），使用纯合成样本经 `Application` 正式识别、续接、修复与取消入口执行真实宿主与工具流程。验证重点是工具参数与返回契约、自动诊断与组件推荐、历史压缩与预算续接证据留存、多工具批次调度与空工具续推、子解释器并行与校验上下文复用、`probeReads` 分片探测、取消清理，以及修复前后文本 ID 和已有译文稳定；不做脆性的全量提示词或会话快照比对。

需要从真实项目日志沉淀新的宿主回归时，用脚本提取最小调用序列后再改配纯合成样本，不提交真实游戏文件或完整会话快照：

```powershell
./scripts/run-dev.cmd python scripts/extract-adaptation-replay.py --project 'D:\GameL10n Data\games\项目ID' --output crates/core/tests/fixtures/adaptation_replay/case.json --purpose '回归目标说明'
```

提取脚本仅读取已提交历史前缀（`historyStorage.bytes`）或旧内嵌消息，去重压缩尾段并剥离加密 reasoning 与工具输出。[剧本提取脚本](../scripts/extract-adaptation-replay.py) · [回放测试入口](../crates/core/tests/adaptation_replay/main.rs)

**测试边界**：固定响应回放只验证宿主在既定固定模型输出下的契约、上下文、调度与数据稳定性，不评估真实模型能力、提示词效果或实际 Token 消耗。真实模型与效率对照需单独用真实样本对比验证。

## GitHub 发布

在 [CHANGELOG.md](../CHANGELOG.md) 整理 `[X.Y.Z]` 的变更条目。提交后推送 `vX.Y.Z` 发布正式版，推送 `vX.Y.Z-rcN` 发布候选版。自动发布仅构建 Windows x64 ZIP。

如需补充其他平台的发行包，在 GitHub Actions 的 Release 工作流中选择 Run workflow，填写已有版本标签（例如 `v0.5.5`），并选择 Linux（x86_64 和 ARM64）、macOS（Apple Silicon）、Linux 和 macOS 或全部平台。构建使用指定标签的源码，产物上传至对应 GitHub Release。[发布流程](../.github/workflows/release.yml)
