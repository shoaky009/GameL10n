# SiglusSceneScriptUtility

- Source: https://github.com/Jirehlov/SiglusSceneScriptUtility
- Upstream license: Unlicense OR 0BSD
- Current distribution, version, download and SHA-256: [current.json](current.json)

The official wheel supplies the shared parser. `adapters/siglus/upstream-patches.json` adds ZIP import support and exposes existing argument-stack string references. Host glue and byte-preserving writers reside in `adapters/siglus`. Published extensions use the current combined archive, verified by SHA-256. Windows extracts its CPython 3.14 native compression module beside that archive. Linux and macOS use the upstream Python implementation with the same archive.
