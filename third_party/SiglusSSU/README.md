# SiglusSceneScriptUtility

- Source: https://github.com/Jirehlov/SiglusSceneScriptUtility
- Upstream license: Unlicense OR 0BSD
- Current distribution, version, download and SHA-256: [current.json](current.json)

The official wheel supplies the shared parser. `adapters/siglus/upstream-patches.json` adds ZIP import support and exposes existing argument-stack string references. Host glue and byte-preserving writers reside in `adapters/siglus`. Published extensions pin the combined archive by SHA-256. Windows extracts its CPython 3.14 native compression module beside that archive. Linux and macOS use the upstream Python implementation with the same archive.

The official 0.5.7 wheel is retained for the earlier pinned libraries. SHA-256: `709752e8048400d326824729dddb167b21005cd3a7878c5827b370dfae2df23e`.
Download: https://files.pythonhosted.org/packages/ca/83/a4aa6717a051913c27e18ca64a89c5f1e68ddb3f5d751ff08dd457e31f3e/siglus_ssu-0.5.7-cp314-cp314-win_amd64.whl
