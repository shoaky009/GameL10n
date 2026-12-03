# Capstone 5.0.6

用于本地 x86/x64 PE 代码分析。宿主支持 Windows x64、Linux x64/arm64、macOS Intel/Apple Silicon。程序直接调用本机原生库。

- 上游：https://github.com/capstone-engine/capstone
- 分发包：https://pypi.org/project/capstone/5.0.6/#files
- 文件：`capstone-5.0.6-py3-none-win_amd64.whl` 中的 `capstone/lib/capstone.dll`
- Wheel SHA-256：`761c3deae00b22ac697081cdae1383bb90659dd0d79387a09cf5bdbb22b17064`
- DLL SHA-256：`651096794b3c3c2a1df24345e22844a0311fca56a4f74ea1cfa29107983760e1`
- 许可：[BSD 3-Clause](LICENSE.TXT)

Windows 构建使用仓库内的 DLL。Linux 从对应架构的 manylinux wheel 提取 `libcapstone.so`，macOS 从 universal2 wheel 提取 `libcapstone.dylib`。构建时核对原始 wheel 和提取文件的 SHA-256，加载时再次核对库的 SHA-256 和 Capstone ABI。发行包携带所用库及其许可证。[固定下载地址与哈希](hosts.json)
