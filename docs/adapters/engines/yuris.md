# YU-RIS 脚本与编码

支持 YPF 466、474、481、482、487 的脚本卷。首次识别读取封包目录并取少量场景及同目录命令表。若 YSTL 编译清单将场景对应到 `userscript` 或 `story` 目录中的源脚本，会在原有样本名额中优先选一个剧情脚本。YPF 487 可搭配 488 版编译清单，清单缺失或结构不符时按成员大小选样。[YPF 487 与 YSTL 488 格式说明](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/engines/yuris.md)

使用 `archive.ypf` 按成员提取或回填，正式适配器可复制 `yuris-ypf474` 组件复用同一实现。目录布局、文件名校验和成员校验均须匹配。传给重建器的替换文件是解压后的完整成员；其余成员保留原存储内容。[封包组件](../templates.md#封包组件) · [YPF 索引与校验参考](https://github.com/dreamsavior/ypf-repacker/blob/bc414b8fb15ecceda8ed0d1bf6229195db25ee8e/ypf-repacker/YPF/YPFHeader.cs)

使用 VNTextPatch 的 `Yuris` 解析器处理解包后的 `.ybn`。YSTB 场景须有同目录的 `ysc.ybn` 命令表，支持纯常量表达式中的文字；YSCF 支持 V2/V5 窗口标题及可确认的过期标题长度。默认严格 CP932。[VNTextPatch 支持范围](vntextpatch.md)

提取时可启用 `includeYurisSources`，用 `yurisSource` 的分组、命令属性及 GOSUB 的 `subroutine` 区分选项、姓名与其他字段。筛选后保留原 ID、顺序和姓名与正文的分组。

指定 `yurisEncoding` 可分别选择 `source`、`output` 为 `cp932` 或 `sjis-tunnel`。隧道的 `mapping` 为有序 BMP 字符串，与无 BOM UTF-16LE 的 `sjis_ext.bin` 槽位一致。为译文和保留原文一同规划，保留已有槽位。

封包、代理加载、字体和译文显示须按当前游戏验证。[Yuris 源码](../../../third_party/VNTextPatch/Scripts/Yuris) · [VNTextProxy 运行文件](../components/vntextproxy-runtime.md)
