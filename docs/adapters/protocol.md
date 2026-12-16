# 适配器 CLI 协议 v1

Python 适配器入口为 `src/adapter.py`。从标准输入读取一份 UTF-8 JSON 请求，将结果写到 `responseFile`。文件响应上限为 256 MiB。旧式请求可用标准输出返回 JSON，诊断写到标准错误。字段使用 camelCase。[请求与响应类型](../../crates/engines/src/protocol.rs)

## 请求与结果

请求包含 `protocolVersion: 1`、`operation`、`sourceDirectory`，按操作提供 `resourceFiles`、`outputDirectory` 等字段。输入目录只读，产物路径相对输出目录。响应包含 `protocolVersion: 1` 和 `success`。

| `operation` | 成功响应字段 | 内容 |
| --- | --- | --- |
| `probe` | `probe` | 识别信息及非空 `requiredFiles`。资源路径须来自候选文件。不支持的资源返回 `probe: null`。 |
| `extract` | `extraction` | `units` 和 `warnings`。 |
| `build` | `build` | 输出的 `files`、`warnings`，以及可选的 `mode` 和启动配置。 |
| `validate` | `validation` | `passed`、`issues` 和 `runtimeStatus`。 |

`build` 使用按文本 ID 索引的译文字典。如果有 `translationsFile`，从该文件读取，其他请求使用内联 `translations`。缺少译文的文本保留原文和身份。

当空译文字典与逐条传入原文产生相同的构建结果和伴随文件时，适配器可在探测结果中声明 `buildHints.acceptsUnchangedBuild: true`。宿主在原文回填阶段传入空字典并检查输出。替换模式仍需逐字节复现原资源。未声明该能力时，原文回填传入所有原文。

构建结果依赖目标语言的适配器可在探测结果中声明 `buildHints.usesTargetLanguage: true`。生成补丁及校验时的 `targetLanguage` 与所选译文使用同一项目语言设置，按语言区分补丁缓存。内置中文回填验收使用 `zh-Hans`。

如果当前游戏的所有译文都必须能直接由严格 CP932 编码，可以在探测结果中声明 `buildHints.fixedOutputEncoding: "cp932"`。固定适用于整份适配器发布包时，也可在 `package.json` 中声明同名字段。宿主据此提前定位不兼容译文。采用 Unicode、隧道映射、字符转义或因资源而异的编码时，省略此声明。运行时编码与字体仍需通过试译验证。

重复解析开销明显时，适配器可在探测结果中声明 `buildHints.patchLocationsVersion: 1`。部分翻译的构建与校验可收到 `patchLocationsFile`，内容为本次所有译文 ID 对应的原始提取条目，包括关联副本。宿主核对原始资源和适配器版本，位置的含义由适配器解释。`patch-locations` 组件按资源分组。缺少完整位置时使用原有构建与校验。使用位置时需核对原文和身份，回读受影响的字段与共享引用，并按格式验证其余数据的完整性。发布验收仍对最终产物做完整复提。

智能适配会复用完整验收已有的阶段计时。当原文提取和局部试译构建都明显耗时，且适配器已打包具有局部回填能力的已登记组件，却尚未声明位置能力时，本次会话的验收结果会给出一次对应的接入方法。

构建可返回可选的 `build.memberReadback`，经宿主传给本次构建对应的 `validate` 请求。记录绑定适配器、源资源哈希与输出目录，组件核对译文和卷顺序。原包、输入或记录不匹配时，适配器执行常规校验。实际产物与已登记成员不符时校验失败。此记录仅在构建与校验之间传递，发布验收仍独立复提最终产物。

常规识别时，资源操作的 `errorKind: "incompatible"` 或旧式未分类失败可尝试下一候选。依赖或 I/O 故障使用 `"dependency"` 或 `"io"`，宿主会停止并报告 `error`。

适配器可在 `responseFile` 中写入 `success: false`、`error` 和适用的 `errorKind` 后以非零状态退出。宿主按协议检查并保留错误详情。

构建或校验失败时，保留写入器或组件报告的具体原因。若能定位到单条译文，在 `error` 中以 `unitId=<JSON 字符串>` 给出该条公开 ID，如 `unitId="script:record:42"`。校验问题直接填写 `validation.issues[].unitId`。缺字或字符无法编码时，给出实际码点（如 `U+C9C1`），宿主可据此检索本次提交的译文。整包错误应说明失败资源和原因。

## 探测与提取

`probeFiles` 提供候选路径、文件长度和可用头部字节数。读取头部以外的内容时，可先在响应中提交 `probeReads: [{path, offset, length}]`，随后从 `probeRanges[].dataPath` 的起点读取相应片段。根据请求中的 `probeReadLimits` 选择范围，完成后返回最终的 `probe`。[识别规则](recognition.md) · [完整字段](../../crates/engines/prompts/adapter-protocol.md)

每条文本有稳定且唯一的 `id`、`resourcePath`、`locator`、`sourceText`、`context`、`kind`，以及可选的 `speaker`。修复或扩展后保留已有文本身份和匹配字段。只提取有显示证据的玩家文字，空白显示槽在资源中原样保留。

当多条提取记录共同引用一个实际存储字段时，可使用资源内稳定的 `sharedTextGroup` 声明关联。组内原文及保护标记必须一致，各条文本仍保留独立 ID 和定位。宿主为每组生成一致的验收译文，并在部分构建中回填组内全部成员。显式译文冲突会报告文本位置。相同的原文内容本身不足以证明共享字段。

需要保留的运行时替换标记可在本条文本的 `protectedTokens` 中声明。标记须在原文中出现，翻译时会恢复并核对。[文本类型](../../crates/translation/src/lib.rs)

## 构建与校验

- `replace` 是默认模式。原文回填保留源资源字节，翻译回填保持原路径与非文本数据。
- `overlay` 输出新增覆盖资源。复提时同时读取原资源和补丁，以已验证的游戏加载顺序合并。安装时会核对所依赖的原始资源。
- `build.files` 声明全部产物，包括重读所需的伴随文件。校验请求的 `resourceFiles` 指向原始输入，`buildMode` 和 `outputFiles` 来自构建结果。
- `validation.issues` 中每项都是阻塞错误，包含 `code`、`message` 和可选的 `unitId`。通过时返回 `passed: true` 和空数组。覆盖限制放入 `warnings`，资源验收的 `runtimeStatus` 为 `"not-tested"`。
- 宿主独立检查源文件哈希、原文往返和翻译后复提。完整验收会检查部分翻译是否保留其他文本及身份。编码、字体和实际显示需单独验证。[验收与运行记录](automatic-adaptation.md#验证与产物)

智能适配的 `test_adapter` 可额外返回 `bitmapFontStyle`，供模型判断补字和原字混排时的外观差异。适配器可通过可选的[同字抽样接口](components.md#位图字库补字)提供样本。该字段不参与 `validation.issues`、发布资格或运行状态判定。

## 启动声明

`probe.launch` 可声明已确认的原游戏入口。修改原 EXE 时，将其登记为 `originalExecutable`，并纳入 `requiredFiles`。配套的已有 `.le.config` 需随所选 EXE 纳入验收并保留原内容。

`build.launch` 的 `location` 为 `"game"` 时指向已有游戏入口，为 `"patch"` 时指向 `build.files` 中的可执行文件。Windows 使用 EXE。Linux 和 macOS 支持具有执行权限的本机程序及带 shebang 的脚本。macOS 的已有游戏可指向 `.app`，补丁自带的应用包须声明其 `Contents/MacOS` 下的实际程序。新增可执行输出须明确声明启动入口。

`executable` 和可选的 `workingDirectory` 均相对安装后的游戏根目录。可选的 `arguments` 在 Windows 上作为命令行尾部原样传递，在 Linux 和 macOS 上按 shell 引号规则拆分后直接传给程序。旧式 `launchExecutable` 指向补丁内的可执行文件，使用游戏根目录和空参数。未声明入口时沿用原配置。

## 依赖与发布

宿主提供包根目录 `adapterDirectory` 和固定工具的 `toolPaths`。通过 `tools/gamel10n_host.py` 使用 `parser`、`component` 和 `write_response`。[宿主接口](../../adapters/components/gamel10n_host.py)

构建或校验需要登记的公开素材时，可以在写入产物之前返回 `success: false`、`errorKind: "dependency"` 和 `requiredAssets: {catalog, files}`。`catalog` 为宿主登记的素材来源 ID，`files` 为对应清单内的文件名。宿主校验共享缓存中的素材，缺失时按登记的地址和哈希获取，随后用同一请求重试一次。`toolPaths.assets` 提供素材名到只读文件路径的映射。

当前执行 Manifest v4 Python 包。Python 与共享引擎库使用包声明的版本。VNTextPatch 使用宿主当前提供的原生工具，验收记录保留当时的工具哈希。正式包和补丁使用不同的发布目录与清单。[正式适配器](artifacts.md#正式适配器) · [兼容性与破坏性变更](developing.md#4-宿主兼容性与破坏性变更) · [协议字段参考](../../crates/engines/prompts/adapter-protocol.md)
