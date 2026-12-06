# BGI / Ethornell 脚本与运行字体

## V1 文本范围

PackFile 和 BURIKO ARC20 由 `python.archives.bgi` 读取索引、选择成员并解码 DSC。带 `BurikoCompiledScriptVer1.00\0` 的脚本可能无扩展名或使用 `._bs` 等后缀。用成员内容和解析结果确认格式。

固定 Python 库 `python.engines.bgi` 已有 `scan_v1(data, encoding=...)`、`export_v1(analysis)` 和 `patch_v1(data, replacements, encoding=...)`。`export_v1` 返回 rows、locators、policies，locators 中的 `message_operand`、`name_operand` 可定位对应的原脚本引用。回填按 operand 提交新文字。保留原资源路径、成员名及位置作为身份，沿用已有适配器的 ID。

按成员核对严格扫描的异常。出现 `semantic_unsupported` 时，优先检查该成员的指令、静态引用和 `Analysis.semantic_diagnostics`。`PROFILE_VNTEXTPATCH` 可辅助比较弱语义扫描的静态事件。动态选择屏幕可能由运行时值组成，弱扫描导出零条不证明完整覆盖。保留未确认的成员字节，登记具体覆盖缺口，继续验证能够安全回填的静态对白。结构失败的短脚本也需单独检查引用和可见文字。

## 中文编码和字体

CP932 小样往返通过时保留已验证的脚本解析器。某些变体的运行库存在 UTF-8 与 CP932 判别路径，先确认实际对白缓冲到达该路径，再决定修改文本的编码。按实际运行时规则复提并核对未改 CP932 字节。仅凭转换函数、导入表或混合 codec 自身回读无法确认游戏支持。

初始化成员可能独立于剧情卷。检查索引中的 `ipl._bp` 等 BP 启动脚本，查找原字体家族名（含全角字符、CP932 和 Unicode 表示）及其配置引用，再检查改动是否适用于对白样式。若确认是固定长度字体名池，验证终止符、边界和引用后按原槽写入，保留其余字节，只有实际译文改变时才修改字体配置。依靠实际文件布局决定可写范围。

对发现的字体用 `windows-font-metrics` 在相同 LOGFONT 参数下测试真实译句和正常原文字形，核对 selectedFace、charSet、missingCount 和字宽。`CreateFontIndirectW` 可能返回替代字体。若游戏使用 `EnumFontFamiliesExW` 选择字体，另核对当前环境中该名称及字符集是否枚举命中，避免英文名称与系统本地化名称（如 SimHei / 黑体）不一致造成选面失败。使用游戏实际约束的字符集，必要时对比 DEFAULT_CHARSET（1）、SHIFTJIS_CHARSET（128）和 GB2312_CHARSET（134）。

试译同时核对解码、字形、测宽和换行。运行时若无法确认具体选择路径，记录代表句和待验证配置。
