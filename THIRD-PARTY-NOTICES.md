# Third-party notices

GameL10n's main application is licensed under GPL-3.0-only; see LICENSE.
Independently licensed components retain their own terms, including the MIT-licensed
FontBridge component in `tools/GameL10n.FontBridge`.
Third-party code, tools and reference materials retain their own licenses and
copyright notices. The project license does not replace those terms.

AOS/SCR format implementation references:

- AosTools: https://github.com/Lasriel/AosTools
- GARbro: https://github.com/morkt/GARbro

The SMIL XP3 filename mapping and parameterized SmileCrypt implementation in
`adapters/components/kirikiri/xp3_smil.py` also follows GARbro's MIT-licensed
`ArcFormats/KiriKiri/ArcXP3.cs` and `CryptAlgorithms.cs`. The complete MIT notice
is retained in that Python module and the embedded built-in adapter sources.

Applicable MIT notices follow. The Rust desktop application does not distribute Windows App SDK or a shared .NET runtime. The fixed VNTextPatch tool retains its source notices and the applicable NativeAOT/.NET component licenses.

## Slint and Rust dependencies

The desktop layer uses Slint 1.18.1 under the GPL-3.0-only option of its upstream
alternative license terms. Slint also offers LicenseRef-Slint-Royalty-free-2.0
and LicenseRef-Slint-Software-3.0; those alternatives are not selected here.
See https://slint.dev/license. Rust dependencies retain their respective licenses;
the dependency versions are recorded in Cargo.lock and each standalone tool's Cargo.lock.

The standalone Linux and macOS glyph rasterizer includes FreeType 2.13.2 and
libpng 1.6.44. Portions of this software are copyright © 1996–2023 The
FreeType Project (www.freetype.org). All rights reserved. The applicable
FreeType License, driver notices, libpng and zlib notices and Rust binding
licenses accompany the executable in `glyphs/GlyphRasterizer-LICENSES.txt`.
[Font library notices](third_party/glyph-rasterizer/GlyphRasterizer-LICENSES.txt)

### FemtoVG and wgpu

The macOS desktop build uses FemtoVG and wgpu for GPU rendering.

MIT License

Copyright 2021 Developers of the femtovg project

Copyright (c) 2025 The gfx-rs developers

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## KiriKiri 2 addFont

The optional Windows x86 addFont plugin by わたなべごう is distributed under
the original KiriKiri 2 license. Its manual and license accompany the DLL in
`tools/adapter-components`. [Upstream plugin](https://github.com/krkrz/krkr2/tree/dec49af97e174d31059c3ccd7efc700ba3c6b788/kirikiri2/trunk/kirikiri2/src/plugins/win32/addFont)

## Noto Sans SC and Noto Serif SC

Unix host tools include Noto Serif SC and its OFL notice for bitmap generation.
The QLIE system-font recipe obtains pinned TrueType fonts and their notices on
demand under the SIL Open Font License 1.1. The generated QLIE fonts have
distinct family names and include the upstream copyright notices and licenses.
[Sources and hashes](third_party/qlie-fonts/sources.json)

## Engine research toolkit

The intelligent adaptation tools can query documentation and source links from
https://github.com/GalTransl/GalTransl-GalGameReverse-Skill.
The localization library includes the upstream Python package and its data,
catalogs, engine and workflow guides, template, license and provenance notices.
GameL10n adapts four modules to read bundled data through Python ZIP imports
and includes an expanded view of the format catalog. The maintenance script rebuilds the
library from the Git revision and source archive digest in the current pin.
[Library pin](third_party/engine-tools/current.json) · [Packaging script](scripts/package_galtransl.py)

The application package includes the current and previous fixed libraries under
`tools/engine-tools`. Previously installed versions may remain in the data
directory's shared `extensions/engine-tools` library. These materials retain
their upstream licenses, including GPLv3 and file-specific third-party notices.
Adapters referring to this library must meet the corresponding source and distribution
obligations. UIF binaries, fonts and hook DLLs are not installed by this integration.

The shared library and the optional standalone UnityFS component use the same
adapted UnityFS reader and writer from upstream revision `d94f9e13efc4d5300f3715c4c69dbb78495823c0`.
It carries its Python source and GPL-3.0-only license into adapters that use it.
[Upstream source](https://github.com/GalTransl/GalTransl-GalGameReverse-Skill/blob/d94f9e13efc4d5300f3715c4c69dbb78495823c0/python/archives/unityfs.py) · [Format references](third_party/GalGameReverse/unity-containers.json)

The shared interpreter uses CPython 3.14.10. Windows packages use the official
[x64 embeddable distribution](https://www.python.org/ftp/python/3.14.10/python-3.14.10-embed-amd64.zip).
Linux and macOS packages use native x86_64 or aarch64 builds supplied by
[python-build-standalone](https://github.com/astral-sh/python-build-standalone/releases/tag/20261201).
The original Python license accompanies the interpreter. The translator uses the
shared runtime when processing resources. Distribution hashes are recorded in
[the interpreter manifest](third_party/python/distributions.json).

## VNTextPatch-net8 / VNTranslationTools

The built-in script parsers include adapted source from
https://github.com/rafael-vasconcellos/VNTextPatch-net8,
commit `c173e4d6aa73090fef9da66229a1eee06eed675f`, originally developed in
https://github.com/arcusmaximus/VNTranslationTools.
Source and local modification notes are in `third_party/VNTextPatch`.

MIT License

Copyright (c) 2021 arcusmaximus

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## AosTools

MIT License

Copyright (c) 2025 Lasriel

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.


## GARbro

The MIT License (MIT)

Copyright (c) 2014-2020 morkt

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Capstone

PE code inspection uses the unmodified Capstone 5.0.6 native library from the official PyPI wheel for the host. Windows x64 uses the DLL, Linux x64 and arm64 use the corresponding ELF shared object, and Intel and Apple Silicon macOS use the universal2 dynamic library.
Source: https://github.com/capstone-engine/capstone
Distribution: https://pypi.org/project/capstone/5.0.6/
The full BSD 3-Clause license accompanies the native library in `tools/vntextpatch/Capstone.LICENSE.TXT`.
Pinned artifact hashes and repository license: `third_party/Capstone/README.md` and `third_party/Capstone/LICENSE.TXT`.

## SiglusSceneScriptUtility

Siglus support bundles the official Windows x64 wheel of SiglusSceneScriptUtility 0.5.9.
The previous 0.5.7 library archives remain available for existing pinned adapters.
Source: https://github.com/Jirehlov/SiglusSceneScriptUtility
License: Unlicense OR 0BSD (the distribution below uses the 0BSD grant).
Local bridge modifications add ZIP import support and expose string references from the existing argument stack.

BSD Zero Clause License

Copyright (C) 2026 by SiglusSceneScriptUtility contributors

Permission to use, copy, modify, and/or distribute this software for any purpose
with or without fee is hereby granted.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH
REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND
FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS
OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER
TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF
THIS SOFTWARE.
