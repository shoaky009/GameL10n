# UnityFS、SerializedFile 与 TextAsset

智能适配可识别 UnityFS 封包和小端 v20、v22 序列化资源。对 `.bundle`、`.assetbundle`、`.unity3d` 和 `.ab`，自动发现会检查最长 4096 字节前缀后的 UnityFS 签名，并用版本字段和封包声明长度核对带前缀的候选。遇到 UnityFS 时，用 `inspect_adapter_component(id="unityfs-bundle")` 给出的 `probeCall` 分页查看节点目录，按节点提取需要检查的 SerializedFile。组件支持 UnityFS 6、7、8 版的未压缩、LZMA、LZ4 和 LZ4HC 数据。

当前固定库的 `python.archives.unityfs` 与复制组件共用读写实现。按需解码块的默认读取预算为 128 MiB，整包重建预算为 64 MiB。替换内容与原节点相同时保留原封包字节。节点内容变化时，块目录中的 16 字节哈希为全零的封包可重建为未压缩格式。组件保留文件前缀并从重建的封包回读核对节点。Addressables 的 catalog、CRC、依赖关系及实际加载的资源须按游戏核对，译文显示由实机试译确认。[UnityFS 格式与读写参考](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/python/archives/unityfs.py)

通过 `copy_adapter_components` 取得 `unity-serialized-file` 后，用 `SerializedFile.text_assets()` 读取小端 v22 资源中的稳定对象 ID、TextAsset 名称和脚本字节。以对象 ID 调用 `rebuild_text_assets`，保留未修改对象、引用和名称。[容器实现](../../../adapters/unity/serialized_file.py)

对 v20 且已剥离 TypeTree 的资源，可通过 `inspect_engine_reference(engine="unity")` 查询随包索引读取器和 Utage 剧情表工具，按实际脚本引用确认布局。

v22 的只读探测用文件映射访问元数据与对象头，可在大资源中分页查找 TextAsset 名称，并通过 MonoBehaviour 的 MonoScript 引用定位官方 StringTable、SharedTableData 和 Utage 对象。`localizationObjects` 给出匹配数量和对象 ID 样本。有未解析引用时，可将对应资源显式传入 `dependencies`。官方语言表按表集合、语言和条目 ID 对照。Utage v22 的类名线索需另行核对字段布局。[Unity String Tables](https://docs.unity3d.com/Packages/com.unity.localization@1.5/manual/StringTables.html)

确认 TextAsset 的脚本语义、编码和实际显示字段后再提取。场景 UI、程序集字符串和字体需要单独调查。显示姓名与其他文本身份分别处理。
