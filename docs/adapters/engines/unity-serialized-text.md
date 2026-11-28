# Unity SerializedFile 与 TextAsset

`unity-serialized-file` 提供小端 Unity SerializedFile v22 容器与 TextAsset 字节读写。UnityFS 和其他序列化版本需要对应解析器。

通过 `copy_adapter_components` 取得后，用 `SerializedFile.text_assets()` 读取稳定的对象 ID、名称和脚本字节。以对象 ID 调用 `rebuild_text_assets`，保留未修改对象、引用和名称。[容器实现](../../../adapters/unity/serialized_file.py)

智能适配抽样区分 UnityFS 封包和小端 v20、v22 序列化资源。UnityFS 先定位成员，若是 Addressables 管理的资源，还要核对实际加载的 catalog。对 v20 且已剥离 TypeTree 的资源，可通过 `inspect_engine_reference(engine="unity")` 查询随包索引读取器和 Utage 剧情表工具，按实际脚本引用确认布局。

v22 的只读探测用文件映射访问元数据与对象头，可在大资源中分页查找 TextAsset 名称，并通过 MonoBehaviour 的 MonoScript 引用定位官方 StringTable、SharedTableData 和 Utage 对象。`localizationObjects` 给出匹配数量和对象 ID 样本。有未解析引用时，可将对应资源显式传入 `dependencies`。官方语言表按表集合、语言和条目 ID 对照。Utage v22 的类名线索需另行核对字段布局。[Unity String Tables](https://docs.unity3d.com/Packages/com.unity.localization@1.5/manual/StringTables.html)

确认 TextAsset 的脚本语义、编码和实际显示字段后再提取。场景 UI、程序集字符串和字体需要单独调查。显示姓名与其他文本身份分别处理。
