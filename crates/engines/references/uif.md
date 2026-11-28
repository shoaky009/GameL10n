# UniversalInjectorFramework 的 Windows 文字与资源路径

| 观察到的现象 | 手册对应能力 | 本地可验证的依据 |
| --- | --- | --- |
| 字节经 ANSI 文本 API 显示 | Text Processor 的 conversion_codepage 默认 932，可按 enabled_apis、每条规则的 apis 选择实际函数。use_tunnel_decoder 与 tunnel_mapping 必须和脚本编码一致。旧 Character Substitution、Tunnel Decoder 配置已经弃用。 | inspect_pe_imports 查实际导入，用 sjis-tunnel 检查相同映射下的保留文本与译文。引擎自行遍历的字节、索引位图字库另查其实际范围。 |
| 游戏列出的字体很少或创建了错误字体 | Font Manager 的 resource_files 给当前进程添加字体。spoof_enumeration 控制家族、字符集及向游戏报告的字符集。使用 spoof_charset 时，创建阶段也要用 spoof_creation / override_charset 对应真实字体。 | windows-font-metrics 核对 GDI 实际选中家族、字重和字形。GDI+ 私有字体集合查 gdiplus-font-bridge。 |
| 怀疑补丁文件未加载 | File Monitor 在 CreateFile 层按路径通配、正则和访问类型记录或重定向。包内成员在引擎解包后才有身份。 | inspect_game_launch 确认启动目标、工作目录，再按格式检查覆盖卷与成员优先级。 |
| 换机器或转区后行为变化 | Locale Emulator 配置控制区域行为。代理名取决于目标实际加载的 DLL。 | 核对宿主进程位数、导入和原有代理；分别在实际启动方式下验证。 |

这些配置用于判定运行路径。GameL10n 的可部署组件、版本和输入约束由 inspect_adapter_component 返回。UIF 未随包提供运行二进制。

[Text Processor](https://github.com/AtomCrafty/UniversalInjectorFramework/blob/80c46c381643e217fa26de5749e4d3efcf9c69f8/README.md#text-processor) · [Font Manager](https://github.com/AtomCrafty/UniversalInjectorFramework/blob/80c46c381643e217fa26de5749e4d3efcf9c69f8/README.md#font-manager) · [File Monitor](https://github.com/AtomCrafty/UniversalInjectorFramework/blob/80c46c381643e217fa26de5749e4d3efcf9c69f8/README.md#file-monitor) · [Locale Emulator](https://github.com/AtomCrafty/UniversalInjectorFramework/blob/80c46c381643e217fa26de5749e4d3efcf9c69f8/README.md#locale-emulator)
