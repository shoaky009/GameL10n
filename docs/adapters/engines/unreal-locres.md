# Unreal Engine 本地化资源

智能适配按文件特征识别 LocRes、标准 Pak 尾部和 IoStore 的 UTOC 索引。旧版 LocRes 缺少版本签名，由组件读取完整条目目录后确认。Pak 与 IoStore 需要按实际容器取得成员。先查本地化目标和语言目录，再选择需要翻译的资源。

对松散或已解包的标准 LocRes v0–v3，复制组件 `unreal-locres` 并运行其 `probeCall` 可获得版本、条目数及一条中文回写的回读结果。正式适配器用 `Locres.entries` 提取文本，按资源路径、命名空间、键和同键出现序号定位。`rebuild` 支持局部或全量替换，`validate` 核对所有条目、原版本及源文哈希。格式参数、富文本标签和复数规则应按游戏样本登记在译文保护规则中。[组件接口](../../../adapters/components/unreal_locres.py)

多个语言文件可能包含同一批键，选择实际源语言后再提取。目标语言、封包挂载顺序及中文字体需通过游戏试译核对。[Epic 本地化概览](https://dev.epicgames.com/documentation/en-us/unreal-engine/localization-overview-for-unreal-engine) · [LocRes 格式与样本](https://github.com/akintos/UnrealLocres)
