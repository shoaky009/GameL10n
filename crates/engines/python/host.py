"""Fixed JSON helper; the Rust host selects OS isolation before running scripts."""
import ast
from datetime import datetime, timezone
import hashlib
from html.entities import name2codepoint
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import traceback
import unicodedata
import zipfile

FILE_ATTRIBUTE_REPARSE_POINT = 0x400
CREATE_NO_WINDOW = 0x08000000
MAX_TIMEOUT_SECONDS = 600
MAX_PROCESS_OUTPUT_BYTES = 1 << 20
MAX_REFERENCE_BYTES = 8 << 20
MAX_SOURCE_FILE_BYTES = 4 << 20
SEARCH_BYTE_BUDGET = 4 << 20
MAX_SEARCH_MATCHES = 20
MAX_SEARCH_FILES = 64
MAX_LAUNCH_SCAN_FILES = 20_000
MAX_QUERY_UTF16 = 256
MAX_ARGUMENTS = 128
MAX_ARGUMENTS_UTF16 = 65_536
MAX_SAMPLE_FILES = 12
MAX_INT64 = (1 << 63) - 1
REFERENCE_CATALOG_PATH = 'catalog/engines.json'
LE_CONFIG_SUFFIX = '.le.config'
MAX_LE_CONFIG_BYTES = 32 * 1024

ISOLATION_BOOTSTRAP = (Path(__file__).with_name('isolation.py').read_text(encoding='utf-8')
                       if '--isolated' in sys.argv[1:] else '')
if ISOLATION_BOOTSTRAP:
    exec(ISOLATION_BOOTSTRAP)
    configure_tempfiles(True)


def safe(root, relative):
    root = Path(root).resolve()
    if not isinstance(relative, str) or not relative or '\\' in relative or ':' in relative:
        raise ValueError('请使用目录内的相对路径。')
    parts = relative.split('/')
    if any(p in ('', '.', '..') for p in parts):
        raise ValueError('路径包含目录穿越。')
    path = root.joinpath(*parts)
    for part in (path, *path.parents):
        if part == root.parent:
            break
        if part.is_symlink() or (part.exists() and getattr(part.lstat(), 'st_file_attributes', 0) & FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError('路径不能使用重解析点。')
    if not path.resolve().is_relative_to(root):
        raise ValueError('路径超出指定目录。')
    return path


def page(text, request):
    # C# offsets and lengths count UTF-16 code units, including in retained tool history.
    encoded = text.encode('utf-16-le', errors='surrogatepass')
    total = len(encoded) // 2
    offset = reference_number(request, 'offset', 0, 0, total)
    length = reference_number(request, 'length', 3200, 1, 16000)
    query = reference_argument(request, 'query', '')
    if len(query.encode('utf-16-le')) // 2 > MAX_QUERY_UTF16:
        raise ValueError('检索词过长。')
    found = True
    if query:
        remaining = encoded[offset * 2:].decode('utf-16-le', errors='surrogatepass')
        match = re.search(re.escape(query), remaining, re.IGNORECASE)
        found = match is not None
        if found:
            position = offset + len(remaining[:match.start()].encode('utf-16-le', errors='surrogatepass')) // 2
            offset = max(offset, position - 240)
    end = min(total, offset + length)
    content = encoded[offset * 2:end * 2].decode('utf-16-le', errors='replace') if found else ''
    return dict(content=content, offset=offset, nextOffset=end,
                more=end < total, totalCharacters=total, queryFound=found)


def workspace_text(request, path):
    suffix = path.suffix.lower()
    return suffix in ('.cs', '.py', '.ps1', '.md', '.json', '.csproj', '.rsp') or (
        request.get('workspaceRoot', False) and path.relative_to(Path(request['root']).resolve()).as_posix().lower().startswith('work/')
        and suffix in ('.txt', '.log', '.csv', '.jsonl'))


def iter_files(directory):
    for current, directories, files in os.walk(directory, followlinks=False):
        directories[:] = [name for name in directories if not (Path(current) / name).is_symlink()
                          and not (getattr((Path(current) / name).lstat(), 'st_file_attributes', 0) & FILE_ATTRIBUTE_REPARSE_POINT)]
        for name in files:
            path = Path(current) / name
            if not path.is_symlink() and not (getattr(path.lstat(), 'st_file_attributes', 0) & FILE_ATTRIBUTE_REPARSE_POINT):
                yield path


class InputFiles:
    """Host-selected original inputs; installed files remain a separate diagnostic view."""
    def __init__(self, request):
        self.root = Path(request['root']).resolve()
        self.overrides = {relative.casefold(): (relative, Path(path))
                          for relative, path in request.get('inputFiles', {}).items()}
        self.excluded = {relative.replace('\\', '/').casefold() for relative in request.get('excludedFiles', [])}
        self.component_source_directory = request.get('componentSourceDirectory', '').casefold()

    def is_component_source(self, relative):
        directory = self.component_source_directory
        key = relative.casefold()
        return bool(directory and (key == directory or key.startswith(directory + '/')))

    def resolve(self, relative):
        logical = safe(self.root, relative)
        if self.is_component_source(relative):
            raise ValueError('优先使用组件接口和小样。排查组件故障时可通过 inspect_adapter_component 定点检查源码')
        selected = self.overrides.get(relative.casefold())
        if selected:
            return logical, selected[1]
        if relative.casefold() in self.excluded:
            raise ValueError(f'文件不属于制作输入：{relative}')
        return logical, logical

    def files(self, relative=''):
        directory = self.root if relative in ('', '.') else safe(self.root, relative)
        if self.is_component_source(relative):
            return
        seen = set()
        for logical in iter_files(directory):
            name = logical.relative_to(self.root).as_posix()
            key = name.casefold()
            if self.is_component_source(name) or (key in self.excluded and key not in self.overrides):
                continue
            seen.add(key)
            yield self.resolve(name)
        prefix = '' if relative in ('', '.') else relative.rstrip('/').casefold() + '/'
        for key, (name, _) in self.overrides.items():
            if key not in seen and key.startswith(prefix):
                yield self.resolve(name)


def list_files(request):
    view = InputFiles(request)
    root = view.root
    relative = request.get('path', '').replace('\\', '/')
    offset = reference_number(request, 'offset', 0, 0, 1_000_000)
    limit = reference_number(request, 'limit', 100, 1, 200)
    import itertools
    files = list(itertools.islice(view.files(relative), offset, offset + limit + 1))
    return dict(files=[dict(path=logical.relative_to(root).as_posix(), bytes=physical.stat().st_size) for logical, physical in files[:limit]],
                more=len(files) > limit, nextOffset=offset + min(len(files), limit))


TEXT_ENCODINGS = {
    'utf8': 'utf-8',
    'cp932': 'cp932',
    'cp936': 'cp936',
    'utf16le': 'utf-16-le',
    'utf16be': 'utf-16-be',
}


def read_file(request):
    logical, path = InputFiles(request).resolve(request['path'])
    if logical.suffix.lower() in ('.key', '.pem', '.pfx') or logical.name.lower().startswith('.env'):
        raise ValueError('不能读取凭据文件。')
    total = path.stat().st_size
    offset = reference_number(request, 'offset', 0, 0, total)
    encoding = request.get('encoding') or ('utf8' if workspace_text(request, logical) else 'hex')
    if encoding != 'hex' and encoding not in TEXT_ENCODINGS:
        raise ValueError('encoding 必须是 hex、utf8、cp932、cp936、utf16le 或 utf16be。')
    default_length = 2048 if encoding == 'hex' else 4096
    length = min(reference_number(request, 'length', default_length, 1, 32768), total - offset)
    with path.open('rb') as stream:
        stream.seek(offset)
        data = stream.read(length)
    end = offset + len(data)
    content = data.hex().upper() if encoding == 'hex' else data.decode(TEXT_ENCODINGS[encoding], errors='replace')
    return dict(bytes=total, content=content, encoding=encoding, offset=offset, length=len(data), more=end < total)


def search_text(request):
    view = InputFiles(request)
    relative = request['path'].replace('\\', '/')
    logical, path = (view.root, view.root) if relative in ('', '.') else view.resolve(relative)
    query = request['query']
    if not query or len(query.encode('utf-16-le')) // 2 > MAX_QUERY_UTF16:
        raise ValueError('搜索文本长度必须在 1 到 256 之间。')
    def search_file(logical, current, offset, budget, maximum):
        encoding = request.get('encoding') or ('utf8' if workspace_text(request, logical) else 'cp932')
        codec = TEXT_ENCODINGS.get(encoding)
        if codec is None:
            raise ValueError('不支持的文字编码。')
        size = current.stat().st_size
        if offset > size:
            raise ValueError('搜索偏移超出文件长度。')
        with current.open('rb') as stream:
            stream.seek(offset)
            data = stream.read(budget)
        content = data.decode(codec, errors='replace')
        exact = content.encode(codec, errors='replace') == data
        matches, offsets, consumed = [], [], len(data)
        for match in re.finditer(re.escape(query), content, re.IGNORECASE):
            start = max(0, match.start() - 80)
            matches.append(content[start:start + len(query) + 160])
            offsets.append(offset + len(content[:match.start()].encode(codec)) if exact else None)
            if len(matches) == maximum:
                consumed = len(content[:match.end()].encode(codec)) if exact else len(data)
                break
        return dict(matches=matches, byteOffsets=offsets, encoding=encoding, scannedBytes=len(data),
                    nextOffset=offset + consumed, more=offset + consumed < size)
    offset = reference_number(request, 'offset', 0, 0, 1_000_000 if path.is_dir() else MAX_INT64)
    if path.is_file():
        return search_file(logical, path, offset, SEARCH_BYTE_BUDGET, MAX_SEARCH_MATCHES)
    import itertools
    extensions = {'.cs','.py','.ps1','.md','.txt','.json','.jsonl','.xml','.csv','.log','.ini','.cfg','.ks','.rpy',
                  '.tjs','.ast','.art','.s','.soc','.ss','.lua','.js','.ts','.html','.css','.scr','.rl',
                  '.csproj','.rsp','.c','.h','.cpp','.hpp','.yaml','.yml','.toml'}
    files = list(itertools.islice(((logical, physical) for logical, physical in view.files(relative)
                                  if logical.suffix.lower() in extensions and not logical.name.lower().startswith('.env')), offset, offset + MAX_SEARCH_FILES + 1))
    results, scanned_bytes, scanned_files, next_offset = [], 0, 0, offset
    next_byte = reference_number(request, 'fileByteOffset', 0, 0, MAX_INT64)
    for logical, current in files[:MAX_SEARCH_FILES]:
        if len(results) >= MAX_SEARCH_MATCHES or scanned_bytes >= SEARCH_BYTE_BUDGET:
            break
        relative = logical.relative_to(view.root).as_posix()
        found = search_file(logical, current, next_byte, min(256 << 10, SEARCH_BYTE_BUDGET - scanned_bytes), MAX_SEARCH_MATCHES - len(results))
        scanned_files += 1
        scanned_bytes += found['scannedBytes']
        results += [dict(path=relative, byteOffset=at, encoding=found['encoding'], excerpt=excerpt)
                    for excerpt, at in zip(found['matches'], found['byteOffsets'])]
        if found['more']:
            next_byte = found['nextOffset']
            break
        next_offset += 1
        next_byte = 0
    return dict(matches=results, scannedFiles=scanned_files, scannedBytes=scanned_bytes,
                nextOffset=next_offset, nextFileByteOffset=next_byte,
                more=next_byte > 0 or next_offset - offset < len(files))


REFERENCE_STOP_WORDS = frozenset(('archive', 'archives', 'engine', 'engines', 'python', 'py',
                                  'format', 'formats', 'script', 'scripts', 'file', 'files',
                                  'reference', 'references', 'tool', 'tools', 'extract', 'extractor', 'unpack', 'unpacker'))
REFERENCE_ALIASES = {'system4': 'alicesoft', 'system40': 'alicesoft'}
REFERENCE_ROOT = 'https://raw.githubusercontent.com/GalTransl/GalTransl-GalGameReverse-Skill/main/'
REFERENCE_SEARCH_USAGE = ('资料命中不代表已验证支持。优先 inspect_engine_reference(engine=id) 读取当前引擎指南与 API；固定版本共享源码库随完整发行包提供，所有项目本地复用，不在分析时补下载。'
                          '用 run_engine_python 调用现成 Python 模块验证样本，避免阅读/改写整套算法；use_engine_reference 可供正式适配器复用。'
                          '本地项目手册用 inspect_engine_reference(path=manual)，格式卡用 path=localPath。按 sourceOffset 翻页；外部调查说明本地缺失的具体能力。'
                          '按文件核对许可并保留来源；不自动部署 UIF、字体或 hook DLL。')
REFERENCE_INSPECT_USAGE = ('先用现成 CLI（run_engine_python 的 module 参数）或 work/*.py 小样本调用 python.engines / python.archives 的现成函数，工具自动提供共享解释器和库。'
                           '模块接口按引擎和版本不同，请按 publicSymbols/指南定位，不要把整个算法改写为 C#。'
                           '只补资源选择、容器与脚本连接及版本差异。需要正式复用时 use_engine_reference 生成固定版本依赖和 Python 组件接口，'
                           '将 JSON CLI 入口放到 src/adapter.py，再通过 test_adapter 验收。可选第三方模块不自动安装，缺依赖需明确报告。')
KIRIKIRI_SUMMARY = 'Kirikiri KS/SOC 内置解析器可读 CP932、带 BOM 的 UTF-8/UTF-16，修改后写 UTF-16；先用 try_builtin_adapter 验证少量解包样本，再 copy_adapter 复用。运行时是否接受 Unicode 须沿实际脚本加载路径确认，未搜到 BOM 常量不能排除支持。不要用 CP932/CP936 混写加私有注释标记代替游戏端解码支持；小样须逐条比较译文与未修改项，编码失败必须明确失败。Unicode 写回后仍要检查原字体是否覆盖中文；有内置日文字体或个别字重叠时，使用 windows-font-metrics 组件并沿字体回退、测宽/绘制及存档设置恢复路径修复，不以全局加字距掩盖缺字。'
KIRIKIRI_FONT_LAYOUT = 'Unicode 脚本可读写不等于原日文字体覆盖中文。检查实际 userFace/defaultFace、System.addFont、mapPrerenderedFont 及 font/reset/restore 路径；先用 windows-font-metrics 在同高度/宽度/charset 下比较原字体和覆盖中文的候选字体。缺字时 getTextWidth 与 drawText 可能使用不同回退或度量，造成个别字重叠；需让测宽和绘制使用同一套已覆盖的字形。优先使用引擎已有字体配置或集中字体选择点，保留原字号、风格及正常日文/符号/ASCII；不要插空格、改译文、全局加 pitch、缩小全文或套 QLIE 专用度量。核对 chDefaultFace 等系统设置及读档恢复是否覆盖新配置，不删除用户存档；必要时只迁移已确认的原字体值。原文构建仍须逐字节一致；中文构建才按已确认条件修改字体配置，并独立核对配置已写入实际生效资源。预渲染字库/GDI 以外后端须单独检查；独立测量通过仍需试译确认游戏内排版。'
BSSCRIPT_GUIDANCE = ('BSScript Rev.6 不是 Bishop GSC 或 KaGuYa 的同一脚本格式，不能按厂商或可见日文直接套解析器。'
                     '先确认头部各段边界、字符串偏移表与池；已有读写和原字节往返结论时直接复用，继续按指令引用区分对白、名称、选择项与资源路径。'
                     '严格 CP932 无法编码简体中文是预期限制；用 inspect_pe_imports 查询实际字体/编码导入和候选调用位置，再确认字节遍历、字符范围及字形路径。'
                     '可检查 cp932-glyph-map 组件，但须验证当前引擎的可用码位和字体映射，不能仅改成 CP936 或把尚未实现的环节判为不支持。')


def reference_argument(item, name, fallback=None):
    value = item.get(name)
    if isinstance(value, str):
        return value
    if fallback is not None:
        return fallback
    raise ValueError('Missing string argument: ' + name)


def reference_number(item, name, fallback, minimum, maximum):
    value = item.get(name, fallback)
    if type(value) is not int:
        raise ValueError(f'参数 {name} 必须是 {minimum} 到 {maximum} 之间的整数。')
    if not minimum <= value <= maximum:
        raise ValueError(f'参数 {name}={value} 超出范围；允许 {minimum} 到 {maximum}，默认 {fallback}。')
    return value


def reference_limit(text, maximum):
    encoded = text.encode('utf-16-le', errors='surrogatepass')
    if len(encoded) <= maximum * 2:
        return text
    return encoded[:maximum * 2].decode('utf-16-le', errors='replace') + '\n[truncated]'


def kirikiri_scn_support():
    return dict(component='kirikiri-scn-text',
                condition='已解密 PSB v2/v3 的 KAGEX SCN。yuz: 名称段可用 xp3-yuz-cx。已认证 Hxv4 且回填反复解密大量场景时可用 xp3-hxv4-scn。',
                next='inspect_adapter_component(id=kirikiri-scn-text)，copy_adapter_components 后直接 run_engine_python 运行组件的 verify JSON CLI，先验证一个原始解包样本。',
                semanticLayer='正文、显示名、选项才是独立译文；朗读/搜索缓存与可见长度由现成 kirikiri_scn writer 同步重算，禁止对它们独立翻译。未知布局要报告具体不兼容项，只扩展该层。',
                existingApis=['python.engines.kirikiri_hxv4_text', 'python.engines.kirikiri_scn', 'python.engines.kirikiri_psb'],
                moduleEntry='run_engine_python(module=python.engines.kirikiri_hxv4_text, arguments=[--help]) 可直接查看现成 CLI，无需编写 runpy 脚本。高层 extract/pack 只解决其声明范围；最终整包重建、字体、脚本覆盖顺序仍需验证。',
                fontCheck='Unicode 读写成功后仍需检查原字体的中文覆盖。内置字体或个别字重叠时，inspect_adapter_component(id=windows-font-metrics) 后直接调用诊断脚本，核对字体回退及旧设置恢复。')


def siglus_reference_capability():
    return dict(id='engine.siglus', version='1.0.0', name='Siglus / Scene.pck',
                upstream='SiglusSceneScriptUtility 0.5.7 (Unlicense OR 0BSD)',
                capabilities=['Scene.pck 解包及重封包', '内嵌源码查询', '字节码参数字符串引用', '变长 UTF-16 回填', 'GDI 字体检查及 FKDS 图片字库补字', '独立中文启动入口'],
                templates=['标准 CD_TEXT/CD_NAME', 'FKDS 气泡对白'],
                sources=['gamel10n_siglus.py', 'siglus_binary.py', 'siglus_font.py', 'siglus_ssu/pck.py', 'siglus_ssu/dat.py', 'siglus_ssu/g00.py', 'siglus_ssu/disam.py', 'siglus_ssu/GEI.py'],
                usage=('inspect_siglus_game 直接分析当前游戏，返回结构、已识别文本和待处理调用；source/query 按需读取内嵌源码。'
                       'copy_adapter id=engine.siglus/version=1.0.0 生成固定依赖和 JSON 调用桥。规则放在 src/tools/siglus-rules.json，'
                       "commandRules:[{command:'精确函数名',argument:1,kind:'dialogue'}] 的 argument 从 0 开始。"
                       '仅选择源码或已验证语义确认的显示参数；不要按字符串内容猜测引用。test_adapter 仍须通过。'),
                limits='引擎版本、显示模板和 EXE 补丁特征分别检查；未识别的调用不自动翻译，游戏实际显示需试译确认。')


VALKYRIA_GUIDANCE = (
    'DAT/SDT 先复用固定库的容器与字符串结构，定长回写能力不代表已支持 VM 变长重定位。'
    '采用追加指令时，须用实际指令解析或调度路径核对跳转基准、返回位置和原入口；从输出实际跳转目标解析正文/姓名/选项，再比较预期译文，sidecar 偏移须与该处一致。'
    '生成的 sidecar 能复提译文不证明引擎会执行它；译文放在不可达尾缀而原指令仍含日文的产物应验收失败。'
    '中文字体先检查 EXE 实际创建/测量/绘制调用：若使用 GDI+，运行 windows-font-metrics（renderer="gdiplus"）对比原字体与候选。'
    'VNTextProxy v0.0.41 只钩取 GDI/Direct2D，私有 GDI 注册不等于 GDI+ 字体创建。'
    '若 fromDC/fromLogfont 失败而 privateCollection 成功，应处理创建入口及集合生命周期，不能因 NotTrueTypeFont 就反复下载或转换字体。'
    '此时先 inspect_adapter_component(id="gdiplus-font-bridge")：固定 x86 组件支持普通导入的 GdipCreateFontFromDC/LogfontA/W，复用私有集合并保留原名 EXE、IAT 地址和 ASLR；不生成机器码补丁。动态/延迟调用或特殊字体变换须另查，不能按厂商套用固定地址。')


def reference_guidance(query):
    guidance = [dict(topic='缺口定位', localPath='guides/extending-engines.md',
                     note='分别确认容器、解码、文本语义、回填、打包、运行显示。缺 writer 或已知算法尚未实现时继续补齐当前层；没有搜索结果不是不支持的证据。')]
    if query == 'kag' or any(term in query for term in ('kirikiri', 'krkr', 'xp3', '吉里吉里', 'hxv4', 'kagex', 'psb', 'scn')):
        guidance.append(dict(topic='Kirikiri 脚本编码', localPath='engines/kirikiri.md', note=KIRIKIRI_SUMMARY))
    if 'qlie' in query or 'imos' in query:
        guidance.append(dict(topic='QLIE 方言', localPath='engines/qlie.md',
                             note='先确认 PACK/Hash 版本与脚本方言。核对内部姓名和显示姓名（＠）、多行对白、^select 与跳转命令、^savetext；[pc,...] 可能是布局命令或显示文本，按实际语法判断，不能一律翻译或冻结。'))
    if 'bishop' in query or 'bsscript' in query or query == 'bsx':
        guidance.append(dict(topic='Bishop 格式区别', localPath='engines/bishop.md', note=BSSCRIPT_GUIDANCE))
    if 'nekosdk' in query or 'nekopack' in query:
        guidance.append(dict(topic='NekoSDK 的解析与显示分别验证', localPath='engines/nekosdk.md',
                             note='先调用 python.archives.nekopack 的 open_pak/read_member/build_pak，以及 python.engines.nekosdk 的 extract_fields/replace_fields。字段为空可能是命令记录变体，不代表无文本；用已解包样本确认结构后只补变体。容器和往返通过后集中处理当前显示路径，避免重新搜索已解决的解包算法。若采用 VNTextProxy，固定代理版本，核对映射表索引、过滤字节和实际 EXE 字符遍历边界，再批量测试边界码位及容量；单个字形探针不证明游戏运行兼容。'))
    if 'valkyria' in query or query == 'sdt':
        guidance.append(dict(topic='Valkyria SDT 与字体创建', localPath='engines/valkyria.md',
                             note=VALKYRIA_GUIDANCE))
    if any(term in query for term in ('cp932', 'sjis', 'shiftjis', 'jis', '字体', '编码', 'alicesoft', 'ain', 'qlie', 'imos')):
        guidance.append(dict(topic='中文编码与字符映射', localPath='guides/jis-substitution.md',
                             note='先证明脚本确为 CP932。映射在整个补丁范围统一规划，避开未翻译正文、姓名、界面字及已有映射；译文缓存保留真实中文。重提取实际产物并比对修改与未修改项。编码可逆不证明原引擎接受私用码位或游戏内字形正确；不能默认部署参考项目的 DLL。'))
    return guidance


def reference_path(path):
    if (not isinstance(path, str) or not path or path.startswith('/')
            or any(part in ('', '.', '..') for part in path.split('/'))
            or any(not (c.isascii() and (c.isalnum() or c in '-_./')) for c in path)):
        raise ValueError('参考索引含无效资源路径。')
    return path


def reference_text(source, path):
    path = reference_path(path)
    try:
        entry = source.getinfo(path)
    except KeyError:
        raise FileNotFoundError('工具库中没有该文件：' + path) from None
    if entry.file_size > MAX_SOURCE_FILE_BYTES:
        raise ValueError('请读取更具体的参考文件。')
    return source.read(entry).decode('utf-8-sig', errors='replace')


REFERENCE_DIRECTORIES = {'engines', 'guides', 'catalog', 'python', 'provenance', 'templates', 'assets'}


def reference_page(source, path, request):
    if path.split('/')[0] not in REFERENCE_DIRECTORIES and path not in ('README.md', 'SKILL.md', 'LICENSE'):
        raise ValueError('请读取本地参考库的文档或模块。')
    if path not in source.NameToInfo:
        prefix = path + '/'
        children = {name[len(prefix):].split('/')[0] for name in source.NameToInfo if name.startswith(prefix)}
        if children:
            listing = '\n'.join(prefix + name for name in sorted(children))
            return dict(directory=True, **page(listing, request))
    return page(reference_text(source, path), request)


def reference_catalog(source):
    index = json.loads(reference_text(source, REFERENCE_CATALOG_PATH))
    engines = index.get('engines') if isinstance(index, dict) else None
    if not isinstance(engines, list) or any(not isinstance(item, dict) for item in engines):
        raise ValueError('引擎参考索引结构已变化。')
    return engines


def related_reference_files(source, engines, query):
    """Find topic guides and helper modules outside the main engine index."""
    terms = reference_terms(query)
    if not terms:
        return []
    registered = {item.get('document') for item in engines}
    registered.update(path for item in engines for path in reference_strings(item, 'python_references'))
    hits = []
    for path in source.NameToInfo:
        if path in registered or path.startswith('engines/garbro/') or path.endswith('/__init__.py'):
            continue
        if path.startswith('python/') and path.endswith('.py'):
            title = path.rsplit('/', 1)[-1][:-3]
        elif path.startswith(('guides/', 'engines/', 'templates/')) and path.endswith('.md'):
            with source.open(path) as stream:
                title = stream.readline(512).decode('utf-8-sig', errors='replace').lstrip('# ').strip()
        else:
            continue
        words = set(reference_terms(path)) | set(reference_terms(title))
        if all(term in words or term in title.casefold() for term in terms):
            hits.append((reference_key(title) != reference_key(query), path, title))
    return [dict(path=path, title=title) for _, path, title in sorted(hits)[:6]]


def reference_strings(item, name):
    values = item.get(name, [])
    return [value for value in values if isinstance(value, str)] if isinstance(values, list) else []


def reference_key(text):
    return ''.join(c for c in text if reference_character(c)).lower()


def reference_character(character):
    category = unicodedata.category(character)
    return ord(character) <= 0xffff and (category.startswith('L') or category == 'Nd')


def reference_terms(text):
    words = ''.join(c if reference_character(c) else ' ' for c in text.lower()).split()
    return list(dict.fromkeys(term for term in words
                              if len(term) >= 2 and term not in REFERENCE_STOP_WORDS))


def reference_rank(item, key, terms):
    identity = reference_argument(item, 'id', '')
    title = reference_argument(item, 'title', '')
    aliases = reference_strings(item, 'aliases')
    if identity == 'kirikiri':
        aliases += ['Hxv4', 'KAGEX', 'PSB SCN']
    exact = (3 if reference_key(identity) == key else
             2 if any(reference_key(alias) == key for alias in aliases) else
             1 if terms and reference_key(title) == key else 0)
    fields = [(identity, 12), (title, 6)]
    fields += [(alias, 10) for alias in aliases]
    fields += [(path, 8) for path in reference_strings(item, 'python_references')]
    fields = [(reference_terms(value), weight) for value, weight in fields]
    matched, score = 0, 0
    for term in terms:
        weight = max(weight if term in words else
                     weight // 2 if len(term) >= 3 and any(word.startswith(term) for word in words) else 0
                     for words, weight in fields)
        if weight:
            matched += 1
            score += weight
    return exact, matched, score


def reference_summary(item, root):
    identity = reference_argument(item, 'id')
    return dict(id=identity, title=reference_limit(reference_argument(item, 'title'), 300),
                aliases=reference_strings(item, 'aliases')[:12],
                documentUrl=root + reference_path(reference_argument(item, 'document')),
                document=reference_argument(item, 'document'),
                sourceUrls=[root + reference_path(path) for path in reference_strings(item, 'python_references')[:16]],
                publicSymbols=item.get('public_symbols'),
                scope=reference_limit(reference_argument(item, 'scope', 'Read the engine page for version and stage limits.'), 1000),
                evidence=reference_limit(reference_argument(item, 'evidence', 'Reference only; no game verification implied.'), 1000),
                readySupport=kirikiri_scn_support() if identity == 'kirikiri' else None)


def registry_rows(archive):
    """Yield searchable registrations and citations from the installed snapshot."""
    if 'catalog/source-registries.json' in archive.NameToInfo:
        catalog = json.loads(reference_text(archive, 'catalog/source-registries.json'))
        for group in ('msg_tool', 'vntextpatch', 'sextractor'):
            for rows in catalog.get(group, {}).values():
                if not isinstance(rows, list):
                    continue
                for row in rows:
                    if not isinstance(row, dict) or 'source' not in row:
                        continue
                    origin = row.get('implementation_source') or row['source']
                    fields = [row['name'], row.get('description_source_claim', ''), row.get('feature_gate', ''),
                              row.get('family_hint', ''), *row.get('aliases', []),
                              row.get('extension', {}).get('value', ''), row.get('module_source', ''),
                              row.get('settings_raw', {}).get('postfix', '')]
                    yield origin['repository'], fields, dict(
                        id=row['id'], source=origin, status=row['status'], active=row.get('active'),
                        scope=row.get('support_claim') or row.get('capability') or row.get('kind_hint') or row.get('capabilities'),
                        **{k: row[k] for k in ('module_source', 'feature_gate', 'settings_raw', 'aliases') if row.get(k)},
                        extension=row.get('extension', {}).get('value'))
    path = ('catalog/expanded-formats.json' if 'catalog/expanded-formats.json' in archive.NameToInfo
            else 'catalog/formats.json')
    if path not in archive.NameToInfo:
        return
    info = archive.getinfo(path)
    if info.file_size > MAX_REFERENCE_BYTES:
        raise ValueError('格式登记索引超出读取上限。')
    for row in json.loads(archive.read(info)).get('formats', []):
        origin = row['source']
        tag = row['tag'].get('value') or ''
        magic = row['magic'].get('nonzero_uint32_le_hex', [])
        fields = [tag, row['family_hint'].get('value'), row['qualified_class'], origin['path'],
                  *(row['extensions'].get('value') or []), *magic]
        local = 'engines/garbro/' + origin['path'].removesuffix('.cs') + '.md'
        yield origin['repository'], fields, dict(
            id=row['id'], source=origin, tag=tag, kind=row['kind'], signatures=magic,
            canWrite=row['capabilities'].get('can_write', {}).get('value'),
            localPath=local if local in archive.NameToInfo else None, status='source_claim')


def manual_format_rows(manual, project):
    """Read capability columns from the pinned release's Markdown tables."""
    headers = []
    for number, line in enumerate(manual.splitlines(), 1):
        if not line.startswith('|'):
            headers = []
            continue
        cells = [cell.strip() for cell in line.strip('|').split('|')]
        if cells[0].endswith(' Type'):
            headers = cells
        elif headers and len(cells) == len(headers) and cells[0].startswith("`"):
            names = re.findall(r'`([^`]+)`', cells[0])
            operations = [key for key, value in zip(headers, cells) if '✔' in value]
            if names and 'Remarks' in headers:
                record = dict(id=project['id'] + ':release:' + names[0], status='upstream_release_table',
                              feature=cells[1].strip("`"), operations=operations, remarks=cells[-1],
                              localPath=project['manual'], query=names[0],
                              citation=project['citation'] + '#L' + str(number))
                yield project['id'], [*names, cells[2]], record


def local_sources(request, query):
    projects = request.get('sourceProjects', [])
    selected = request.get('source')
    if selected and selected not in {p['id'] for p in projects}:
        raise ValueError('未知的参考项目 ID。')
    terms = set(reference_terms(query))
    overviews = []
    source_ids = set()
    for project in projects:
        if selected and selected != project['id']:
            continue
        aliases = [alias for alias in project['aliases']
                   if re.search(r'(?<![a-z0-9])' + re.escape(alias) + r'(?![a-z0-9])', query, re.I)]
        if aliases or selected:
            source_ids.add(project['id'])
            for alias in aliases:
                terms.difference_update(reference_terms(alias))
        if aliases or selected or any(topic.lower() in query.lower() for topic in project.get('topics', [])):
            overviews.append(project)
    hits = []

    registered_files = {p['id']: p['registeredFiles'] for p in projects if 'registeredFiles' in p}
    repositories = {p['id']: p['citation'].split('/tree/')[0].split('/blob/')[0] for p in projects}

    def collect(rows):
        for repo, fields, record in rows:
            if source_ids and repo not in source_ids:
                continue
            words = {term for field in fields if isinstance(field, str)
                     for term in [*reference_terms(field), reference_key(field)]}
            score = len(terms & words)
            if score or (not terms and source_ids):
                origin = record.get('source', {})
                if origin and repo in repositories:
                    location = 'tree' if 'git_tree' in origin else 'blob'
                    line = '#L' + str(origin['line']) if 'line' in origin else ''
                    record['citation'] = f"{repositories[repo]}/{location}/{origin['commit']}/{origin['path']}{line}"
                files = registered_files.get(repo)
                if files and files['commit'] == origin.get('commit') and origin['path'] in files['paths']:
                    record.update(localPath=files['paths'][origin['path']], query=origin.get('symbol'))
                hits.append((score, repo, record))

    for project in projects:
        if project.get('formatTable') and request.get('formatManual'):
            collect(manual_format_rows(request['formatManual'], project))
    result = {}
    if request.get('library') and (terms or source_ids):
        try:
            with zipfile.ZipFile(request['library']) as archive:
                collect(registry_rows(archive))
        except (OSError, zipfile.BadZipFile, KeyError, ValueError) as error:
            result['registryError'] = reference_limit(str(error), 500)
    # Release capability columns answer operation questions ahead of builder-only rows.
    hits.sort(key=lambda hit: (-hit[0], hit[2]['status'] != 'upstream_release_table', hit[1], hit[2]['id']))
    offset = reference_number(request, 'sourceOffset', 0, 0, 1000000)
    rows = [row for _, _, row in hits[offset:offset + 4]]
    if overviews:
        result['projects'] = overviews
    if hits or offset or selected:
        result.update(registrations=rows, totalRegistrations=len(hits),
                      nextSourceOffset=offset + len(rows) if offset + len(rows) < len(hits) else None)
    return result


def search_engine_references(request):
    query = reference_argument(request, 'query').strip()
    if not 2 <= len(query.encode('utf-16-le')) // 2 <= 128:
        raise ValueError('请使用 2 到 128 字符的引擎名称、别名或格式标识查询。')
    key = reference_key(query)
    if key in ('siglus', 'siglusengine', 'scenepck'):
        return dict(query=query, status='bundled', capability=siglus_reference_capability(), **local_sources(request, query))
    if len(key) < 2:
        raise ValueError('查询必须包含引擎名称或格式标识。')
    key = REFERENCE_ALIASES.get(key, key)
    terms = [REFERENCE_ALIASES.get(term, term) for term in reference_terms(query)]
    root = REFERENCE_ROOT
    if request.get('revision'):
        root = root.replace('/main/', '/' + request['revision'] + '/')
    url = root + REFERENCE_CATALOG_PATH
    error, content_hash, retrieved_at = None, None, None
    matches, files, total = [], [], 0
    try:
        if request.get('referenceIndexError'):
            raise OSError(request['referenceIndexError'])
        with zipfile.ZipFile(request['library']) as source:
            content = reference_text(source, REFERENCE_CATALOG_PATH)
            content_hash = hashlib.sha256(content.encode('utf-8')).hexdigest()
            retrieved_at = datetime.now(timezone.utc).isoformat()
            index = json.loads(content)
            engines = index.get('engines') if isinstance(index, dict) else None
            if not isinstance(engines, list) or any(not isinstance(item, dict) for item in engines):
                raise ValueError('引擎参考索引结构已变化。')
            files = related_reference_files(source, engines, query)
        ranked = [(reference_rank(item, key, terms), item) for item in engines]
        ranked = [(rank, item) for rank, item in ranked if rank[0] or rank[1]]
        ranked.sort(key=lambda pair: (*(-value for value in pair[0]), pair[1]['id']))
        total = len(ranked)
        matches = [reference_summary(item, root) for _, item in ranked[:6]]
    except (OSError, zipfile.BadZipFile, KeyError, ValueError) as exception:
        error = reference_limit(str(exception), 500)
    sources = local_sources(request, query)
    if files:
        sources['referenceFiles'] = files
    if request.get('localComponents'):
        sources['components'] = request['localComponents']
    return dict(query=query, status='queried' if error is None else 'unavailable', error=error, **sources,
                indexUrl=url, contentSha256=content_hash,
                retrievedAt=retrieved_at, reused=bool(content_hash), stale=False,
                totalMatches=total, matches=matches, more=total > len(matches),
                hint='请改用具体引擎名、别名或格式标识；archive、engine 等泛词不作为检索依据。未命中不代表不支持。' if error is None and total == 0 and not sources else None,
                guidance=reference_guidance(key),
                furtherResearch=dict(engines='engines', guides='guides', modules='python',
                                     formatNotes='catalog/format-research.md', provenance='provenance/NOTICE.md'),
                usage=REFERENCE_SEARCH_USAGE)


def reference_patch_delivery(engine):
    if engine == 'kirikiri':
        return dict(module='python.archives.xp3',
                    call="build([(name, bytes), ...], filter_name='none')",
                    condition='现有证据已确认无过滤器及覆盖加载优先级。过滤型 XP3 沿用已验证的对应 writer，不能默认用明文包替代。')
    if engine == 'artemis':
        return dict(module='python.archives.pfs',
                    call='build([(name, bytes, unknown), ...], version=observed_version, name_encoding=observed_encoding)',
                    condition='现有证据已确认独立 PFS 数字卷及加载优先级，沿用已确认的卷版本、命名和路径规则。')
    return None


def eagls_support():
    return dict(component='eagls-script',
                verifyCall=dict(tool='try_builtin_adapter', arguments=dict(format='eagls-script', directory='work', files=['sample.dat'])),
                archiveModule='python.archives.eagls',
                runtimeReference='https://github.com/vagmr/Eagls_engine_tool/blob/b7e4c68c71e8796c0e215c9559ef375fbfdde863/src/codec/exe_patch.cpp',
                runtimeCondition='GBK 显示补丁是已知程序特征的参考实现；先确认实际解码、字符集与匹配条件，不按引擎名称直接套用。',
                usage='先按索引 offset/size 取完整加密脚本成员，复用组件的 ScriptText.fields/build；只补未支持的界面字段和当前编码/运行路径。',
                identity='resourcePath 指外层 PAK，成员放入 locator/context。speaker_refs 表示姓名字段或变量引用；译后姓名不能直接充当稳定 speaker 身份。')


def inspect_engine_reference(request):
    if 'sourceDocument' in request:
        return dict(path=request['path'], **page(request['sourceDocument'], request))
    if 'engine' not in request and 'path' in request:
        path = reference_path(request['path'])
        with zipfile.ZipFile(request['library']) as source:
            return dict(path=path, revision=request.get('revision'), **reference_page(source, path, request))
    engine = reference_argument(request, 'engine')
    with zipfile.ZipFile(request['library']) as source:
        selected = next((item for item in reference_catalog(source)
                         if reference_argument(item, 'id', '').lower() == engine.lower()), None)
        if selected is None:
            raise ValueError('请使用 search_engine_references 返回的精确引擎 ID。')
        path = reference_path(reference_argument(request, 'path', reference_argument(selected, 'document')))
        result = dict(path=path, revision=request.get('revision'), **reference_page(source, path, request))
        directory = selected['document'].removesuffix('.md')
        if any(name.startswith(directory + '/') for name in source.NameToInfo):
            result['guideDirectory'] = directory
        result.update(engine=engine, publicSymbols=selected.get('public_symbols'),
                      pythonModules=reference_strings(selected, 'python_references'),
                      readySupport=kirikiri_scn_support() if engine == 'kirikiri' else None,
                      fontLayout=KIRIKIRI_FONT_LAYOUT if engine == 'kirikiri' else None,
                      usage=REFERENCE_INSPECT_USAGE)
        if engine == 'valkyria':
            result['runtimeGuidance'] = VALKYRIA_GUIDANCE
        if engine == 'eagls':
            result['readySupport'] = eagls_support()
        delivery = reference_patch_delivery(reference_argument(selected, 'id').lower())
        if delivery:
            result['patchDelivery'] = dict(delivery,
                usage='仅输出修改成员及必要伴随资源，原资源＋补丁联合复提并保留文本身份；沿用现有验收阶段。',
                fallback='规则或复用能力不明时保持 replace；不为体积增加研究调用、下载或 Hook 开发。')
        return result


def library(request):
    if request.get('engine'):
        return inspect_engine_reference(request)
    if request.get('path'):
        path = reference_path(request['path'])
        with zipfile.ZipFile(request['library']) as source:
            return dict(path=path, **page(reference_text(source, path), request))
    return search_engine_references(request)


def builtin_sources(request):
    parser = reference_argument(request, 'parserType').removeprefix('VNTextPatch.Shared.Scripts.')
    namespace, separator, _ = parser.rpartition('.')
    engine_path = 'vendor/Scripts/' + (namespace.replace('.', '/') + '/' if separator else parser + '.cs')
    def selected(path):
        return path.endswith('.cs') and (
            path in ('worker/Worker.cs', 'worker/Formats.cs', 'worker/Protocol.cs', 'worker/Serialization/VnTextPatchJson.cs',
                     'vendor/Scripts/PlainTextScript.cs', 'vendor/Scripts/Range.cs')
            or namespace == 'Yuris' and path == 'worker/YurisTextEncoding.cs'
            or namespace in ('AdvHd', 'Majiro', 'Yuris') and path == 'worker/ScriptTextEncoding.cs'
            or path.startswith('vendor/Util/')
            or path.startswith('vendor/') and '/' not in path[7:]
            or (path.startswith(engine_path) if separator else path == engine_path))
    with zipfile.ZipFile(request['bundle']) as archive:
        entries = sorted((item for item in archive.infolist() if selected(item.filename)), key=lambda item: item.filename)
        if 'path' not in request:
            return dict(sourceFiles=[dict(path=item.filename, bytes=item.file_size) for item in entries])
        path = reference_argument(request, 'path').replace('\\', '/')
        entry = next((item for item in entries if item.filename == path), None)
        if entry is None:
            raise ValueError('该路径不在所选解析器的源码索引中，请先读取 inspect_builtin_adapter 返回的 sourceFiles。')
        if entry.file_size > MAX_SOURCE_FILE_BYTES:
            raise ValueError('内置解析器单个源码文件超过读取上限。')
        content = archive.read(entry).decode('utf-8-sig')
        encoded = content.encode('utf-16-le')
        total = len(encoded) // 2
        offset = min(reference_number(request, 'offset', 0, 0, 2**31-1), total)
        length = reference_number(request, 'length', 12000, 1, 24000)
        end = min(total, offset + length)
        return dict(format=request.get('format'), path=path, offset=offset, length=end-offset,
                    totalLength=total, nextOffset=end, truncated=end < total,
                    content=encoded[2*offset:2*end].decode('utf-16-le', errors='replace'))


def prepare_siglus(request):
    assets = Path(request['assets'])
    wheel = assets / 'third_party/SiglusSSU/siglus_ssu-0.5.7-cp314-cp314-win_amd64.whl'
    wheel_hash = hashlib.sha256(wheel.read_bytes()).hexdigest()
    if wheel_hash != '709752e8048400d326824729dddb167b21005cd3a7878c5827b370dfae2df23e':
        raise ValueError('内置 Siglus 上游工具哈希不一致。')
    patches = json.loads((assets / 'adapters/siglus/upstream-patches.json').read_text(encoding='utf-8-sig'))
    files = {}
    with zipfile.ZipFile(wheel) as source:
        for entry in source.infolist():
            if entry.is_dir():
                continue
            name, data = entry.filename, source.read(entry)
            if name in patches:
                text = data.decode('utf-8').replace('\r\r\n', '\n').replace('\r\n', '\n')
                for old, new in patches[name]:
                    if text.count(old) != 1:
                        raise ValueError('Siglus 上游接口发生变化。')
                    text = text.replace(old, new)
                data = text.encode('utf-8')
            files[name] = data
    files['glyph_rasterizer.py'] = (assets / 'adapters/components/shared/glyph_rasterizer.py').read_bytes()
    for name in ('gamel10n_siglus.py', 'siglus_binary.py', 'siglus_font.py'):
        files[name] = (assets / 'adapters/siglus' / name).read_bytes()
    identity = hashlib.sha256(''.join(name + ':' + hashlib.sha256(data).hexdigest() + '\n' for name, data in sorted(files.items())).encode()).hexdigest()
    root = Path(request['shared']) / 'siglus' / identity[:20]
    for name, data in files.items():
        if os.name != 'nt' and name.endswith('.pyd'):
            continue
        path = safe(root, name)
        if path.exists():
            if hashlib.sha256(path.read_bytes()).digest() != hashlib.sha256(data).digest():
                raise ValueError('共享 Siglus 文件已变化：' + name)
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
    entry = root / 'adapter.py'
    content = b'import sys\nfrom gamel10n_siglus import main\nsys.exit(main())\n'
    if entry.exists() and entry.read_bytes() != content:
        raise ValueError('共享 Siglus 入口已变化。')
    entry.write_bytes(content)
    return dict(entry=str(entry), library=str(root), revision=identity[:40], librarySha256=identity, sourceSha256=wheel_hash, kind='siglus')


def prepare_siglus_zip(request):
    library = Path(request['library'])
    root = Path(request['shared']) / 'references' / request['reference']['revision']
    target = root / 'library.zip'
    if target != library:
        target.parent.mkdir(parents=True, exist_ok=True)
        data = library.read_bytes()
        if target.exists() and target.read_bytes() != data:
            raise ValueError('共享 Siglus 工具内容不一致。')
        if not target.exists(): target.write_bytes(data)
    if os.name == 'nt':
        name = 'siglus_ssu/native_accel.cp314-win_amd64.pyd'
        with zipfile.ZipFile(library) as archive:
            data = archive.read(name)
            if len(data) > MAX_REFERENCE_BYTES: raise ValueError('Siglus 原生加速模块大小异常。')
        native = safe(root / 'native', name)
        native.parent.mkdir(parents=True, exist_ok=True)
        if native.exists() and native.read_bytes() != data:
            raise ValueError('Siglus 原生加速模块内容已变化。')
        if not native.exists(): native.write_bytes(data)
    entry = root / 'adapter.py'
    content = b'import sys\nfrom gamel10n_siglus import main\nsys.exit(main())\n'
    if entry.exists() and entry.read_bytes() != content: raise ValueError('共享 Siglus 入口已变化。')
    if not entry.exists(): entry.write_bytes(content)
    return dict(request['reference'], entry=str(entry), library=str(target))


PROBE_RUNNER = '''
import json, os, runpy, sys
from pathlib import Path

sys.dont_write_bytecode = True

sample_root = os.environ.get('GAMEL10N_SAMPLE_ROOT')
sample_output = os.environ.get('GAMEL10N_SAMPLE_FILES')
sample_extensions = set(json.loads(os.environ.get('GAMEL10N_SAMPLE_EXTENSIONS', '[]')))
written_files = {}
written_bytes = 0
written_partial = False
registered_samples = {}

def select_script_samples(layouts, limit=2):
    """Select members covering the most distinct observed record layouts within the sample budget."""
    if not 1 <= limit <= 12:
        raise ValueError('script sample limit must be 1..12')
    remaining = {name: set(features) for name, features in layouts.items()}
    selected = []
    covered = set()
    while remaining and len(selected) < limit:
        name = max(remaining, key=lambda item: len(remaining[item] - covered))
        covered.update(remaining.pop(name))
        selected.append(name)
    return selected

def save_sample(path, data):
    """Save complete experimental bytes under workspace work/ for host parser checks."""
    if not sample_root:
        raise ValueError('save_sample requires a workspace sample root')
    if not isinstance(path, str):
        raise TypeError('sample path must be a work/ relative string')
    relative = path.replace('\\\\', '/')
    parts = relative.split('/')
    if (parts[0] != 'work' or any(part in ('', '.', '..') for part in parts)
            or ':' in relative or len(relative.encode('utf-8')) > 512):
        raise ValueError('sample path must be a normalized work/ relative file')
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise TypeError('sample data must be bytes, bytearray or memoryview')
    size = memoryview(data).nbytes
    key = relative.casefold()
    if ((key not in registered_samples and len(registered_samples) >= 12)
            or sum(item[1] for old, item in registered_samples.items() if old != key) + size > (64 << 20)):
        raise ValueError('samples exceed the 12 file / 64 MiB budget')
    root = Path(sample_root).resolve()
    target = (root / relative).resolve()
    if not target.is_relative_to(root / 'work'):
        raise ValueError('sample path resolves outside workspace work/')
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(data)
    registered_samples[key] = (relative, size)
    return relative

def record_sample(event, args):
    global written_bytes, written_partial
    if not sample_root or not sample_extensions:
        return
    if event == 'open' and len(args) == 3:
        path, mode, flags = args
        if not isinstance(flags, int) or not flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND):
            return
    elif event == 'os.rename' and len(args) == 4 and args[3] in (None, -1):
        path = args[1]
    else:
        return
    if not isinstance(path, (str, bytes)):
        return
    try:
        path = os.fsdecode(path)
        if Path(path).suffix.lower() not in sample_extensions:
            return
        relative = os.path.relpath(os.path.abspath(path), sample_root).replace(os.sep, '/')
        if relative.split('/')[0] not in ('work', 'resources'):
            return
        key = relative.casefold()
        if key in written_files:
            return
        size = len(json.dumps(relative, ensure_ascii=True).encode('ascii')) + 2
        if len(written_files) >= 128 or len(relative.encode('utf-8')) > 512 or written_bytes + size > (60 << 10):
            written_partial = True
            return
        written_files[key] = relative
        written_bytes += size
    except (OSError, ValueError, UnicodeError):
        return

sys.addaudithook(record_sample)

def write_report(*, status, **fields):
    path = os.environ.get('GAMEL10N_REPORT_FILE')
    if not path:
        raise ValueError('write_report 需要 run_engine_python 的 reportFile 参数。')
    Path(path).write_text(json.dumps(dict(status=status, **fields), ensure_ascii=False,
                                    allow_nan=False), encoding='utf-8')

args = sys.argv[1:]
sys.argv = args[1:] if args[0] == '-m' else args
globals_ = dict(write_report=write_report, save_sample=save_sample, select_script_samples=select_script_samples,
                resource_directory=resource_directory, resource_files=resource_files, resource_paths=resource_paths)
try:
    if args[0] == '-m':
        runpy.run_module(args[1], run_name='__main__', init_globals=globals_)
    else:
        runpy.run_path(args[0], run_name='__main__', init_globals=globals_)
finally:
    if sample_output:
        Path(sample_output).write_text(json.dumps(dict(files=list(written_files.values()),
                                                samples=[item[0] for item in registered_samples.values()], partial=written_partial),
                                                ensure_ascii=True), encoding='utf-8')
'''


def resource_arguments(request):
    """Resolve selected resources/ aliases in tool arguments and JSON input."""
    paths = {('resources/' + relative.replace('\\', '/')).casefold(): str(path)
             for relative, path in request.get('resourcePaths', {}).items()}
    if not paths:
        return request

    def resolve(value):
        if isinstance(value, str):
            return paths.get(value.replace('\\', '/').casefold(), value)
        if isinstance(value, list):
            return [resolve(item) for item in value]
        if isinstance(value, dict):
            return {key: resolve(item) for key, item in value.items()}
        return value

    request = dict(request)
    request['arguments'] = resolve(request.get('arguments', []))
    if isinstance(request.get('stdin'), str):
        try:
            data = json.loads(request['stdin'])
        except (ValueError, RecursionError):
            pass
        else:
            request['stdin'] = json.dumps(resolve(data), ensure_ascii=False)
    return request


def run(request):
    request = resource_arguments(request)
    workspace = Path(request['workspace']).resolve()
    sample_extensions = request.get('sampleExtensions', [])
    if (not isinstance(sample_extensions, list) or len(sample_extensions) > 64
            or any(not isinstance(ext, str) or len(ext) > 16 for ext in sample_extensions)):
        raise ValueError('样本扩展名列表无效。')
    report = request.get('reportFile')
    previous_report = None
    if report is not None:
        if not isinstance(report, str) or not report.startswith('work/') or not report.endswith('.json'):
            raise ValueError('reportFile 必须是 work/ 下的 JSON 输出文件。')
        report_path = safe(workspace, report)
        if report_path.exists():
            stat = report_path.stat()
            previous_report = (stat.st_mtime_ns, stat.st_ctime_ns, stat.st_size)
    question = request.get('questionId')
    if question is not None and (not isinstance(question, str) or not 1 <= len(question.encode('utf-8')) <= 80
                                 or not all(c.isalnum() or c in '-_.' for c in question)):
        raise ValueError('questionId 必须为 1～80 字节的字母、数字或 -_.。')
    script = request.get('script')
    module = request.get('module')
    if bool(script) == bool(module):
        raise ValueError('script 和 module 必须且只能指定一个。')
    if script:
        script = script.replace('\\', '/')
        if not script.startswith(('work/', 'src/tools/')) or not script.lower().endswith('.py'):
            raise ValueError('脚本必须是 work/*.py 或已存在的 src/tools/*.py。')
        path = safe(workspace, script)
        if 'content' in request:
            if not script.startswith('work/'):
                raise ValueError('内联分析脚本必须位于 work/；正式源码请用 write_file 修改。')
            if not isinstance(request['content'], str) or len(request['content'].encode('utf-8')) > 512 << 10:
                raise ValueError('单次写入文件过大。')
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(request['content'], encoding='utf-8', newline='\n')
        target = [str(path)]
    else:
        if (module not in ('python.detect', 'python.common.jis_workflow')
                and not re.fullmatch(r'(?:python\.(?:engines|archives)|siglus_ssu)\.[A-Za-z_][A-Za-z_0-9]*(?:\.[A-Za-z_][A-Za-z_0-9]*)*', module)):
            raise ValueError('只能调用已固定的引擎库模块。')
        target = ['-m', module]
    extra = [str(workspace / 'src'), str(workspace), request.get('library', '')]
    input_roots = [str(Path(request['resourceDirectory']).resolve())] if request.get('resourceDirectory') else []
    for resource_path in request.get('resourcePaths', {}).values():
        parent = Path(resource_path).resolve().parent
        if not any(parent.is_relative_to(root) for root in input_roots):
            input_roots.append(str(parent))
    code = ((ISOLATION_BOOTSTRAP + '\nconfigure_tempfiles(True)\n' if ISOLATION_BOOTSTRAP else '')
            + Path(__file__).with_name('readonly_inputs.py').read_text(encoding='utf-8') + '\n'
            + 'import json,os,sys;from pathlib import Path\n'
            + 'inputs=json.loads(Path(os.environ["GAMEL10N_RESOURCE_INPUTS"]).read_text(encoding="utf8"))\n'
            + 'protect_inputs(inputs["roots"])\n'
            + 'sys.dont_write_bytecode=True;sys.path[:0]=' + repr([p for p in extra if p]) + '\n'
            + 'resource_directory=Path(inputs["directory"])\n'
            + 'resource_paths={k:Path(v) for k,v in inputs["paths"].items()}\n'
            + 'resource_files=list(resource_paths)\n' + PROBE_RUNNER)
    arguments = request.get('arguments', [])
    if not isinstance(arguments, list) or len(arguments) > MAX_ARGUMENTS or not all(isinstance(v, str) for v in arguments) or sum(len(v.encode('utf-16-le')) // 2 for v in arguments) > MAX_ARGUMENTS_UTF16:
        raise ValueError('参数无效。')
    environment = os.environ.copy()
    environment.pop('GAMEL10N_REPORT_FILE', None)
    environment.pop('GAMEL10N_QUESTION_ID', None)
    for name in ('GAMEL10N_SAMPLE_ROOT', 'GAMEL10N_SAMPLE_FILES', 'GAMEL10N_SAMPLE_EXTENSIONS'):
        environment.pop(name, None)
    paths = request.get('toolPaths') or {}
    for field, name in (('glyphRasterizer', 'GAMEL10N_GLYPH_RASTERIZER'), ('glyphFont', 'GAMEL10N_GLYPH_FONT')):
        if paths.get(field):
            environment[name] = paths[field]
    if paths.get('hostCommand'): environment['GAMEL10N_ADAPTER_HOST'] = json.dumps(paths['hostCommand'])
    if paths.get('vnTextPatchCommand'): environment['GAMEL10N_VNTEXTPATCH_COMMAND'] = json.dumps(paths['vnTextPatchCommand'])
    # Reports are workspace-relative even when the probe uses a different working directory.
    if report is not None:
        report_path.parent.mkdir(parents=True, exist_ok=True)
        environment['GAMEL10N_REPORT_FILE'] = str(report_path)
    if question is not None:
        environment['GAMEL10N_QUESTION_ID'] = question
    script_hash = hashlib.sha256(path.read_bytes()).hexdigest() if script else None
    sample_directory = safe(workspace, 'work')
    sample_directory.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='.sample-files-', dir=sample_directory) as tracking:
        sample_path = Path(tracking) / 'written.json'
        input_path = Path(tracking) / 'inputs.json'
        input_path.write_text(json.dumps(dict(roots=input_roots,
            directory=str(request.get('resourceDirectory') or workspace / 'resources'),
            paths=request.get('resourcePaths', {}))), encoding='utf8')
        environment['GAMEL10N_RESOURCE_INPUTS'] = str(input_path)
        environment.update(GAMEL10N_SAMPLE_ROOT=str(workspace), GAMEL10N_SAMPLE_FILES=str(sample_path),
                           GAMEL10N_SAMPLE_EXTENSIONS=json.dumps(sample_extensions))
        result = run_process([sys.executable, '-I', '-B', '-X', 'utf8', '-c', code, *target, *arguments], workspace, request, environment)
        if sample_path.is_file():
            try:
                sample_path = safe(workspace, sample_path.relative_to(workspace).as_posix())
                with sample_path.open('rb') as stream:
                    tracked = json.loads(stream.read((128 << 10) + 1))
                if not isinstance(tracked.get('files'), list) or len(tracked['files']) > 128:
                    raise ValueError('输出样本列表超限。')
                result['writtenFiles'] = [file for file in tracked['files']
                                          if isinstance(file, str) and file.startswith(('work/', 'resources/'))
                                          and safe(workspace, file).is_file()]
                result['writtenFilesPartial'] = tracked.get('partial') is True
                samples = tracked.get('samples', [])
                if not isinstance(samples, list) or len(samples) > MAX_SAMPLE_FILES:
                    raise ValueError('registered sample list exceeds its budget')
                result['registeredSamples'] = [file for file in samples
                                               if isinstance(file, str) and file.startswith('work/')
                                               and safe(workspace, file).is_file()]
            except (OSError, ValueError, TypeError) as error:
                result['writtenFilesError'] = str(error)
    result['executionSucceeded'] = result['success']
    if question is not None:
        result['questionId'] = question
    if script_hash is not None:
        result['scriptSha256'] = script_hash
    if report is not None:
        try:
            # Recheck scope after running user-written code; a stale report is never a new observation.
            report_path = safe(workspace, report)
            stat = report_path.stat()
            if previous_report == (stat.st_mtime_ns, stat.st_ctime_ns, stat.st_size):
                raise ValueError('脚本未更新 reportFile，不能复用上次实验报告。')
            with report_path.open('rb') as stream:
                data = stream.read(MAX_REFERENCE_BYTES + 1)
            if len(data) > MAX_REFERENCE_BYTES:
                raise ValueError('实验报告超过 8 MiB，请拆分实验或缩小报告。')
            result['report'] = experiment_report(data)
            result['report'].update(file=report, sha256=hashlib.sha256(data).hexdigest(), bytes=len(data),
                                    source='script-observation', validation=False)
            if result['report']['status'] == 'failed':
                result['success'] = False
                result['error'] = result['error'] or '实验报告记录失败，请检查报告与诊断。'
        except (OSError, ValueError, RecursionError) as error:
            if isinstance(error, FileNotFoundError):
                state = '脚本执行成功，但' if result['executionSucceeded'] else '脚本执行失败，且'
                reason = f'{state}未生成声明的报告：{report}。'
            else:
                reason = str(error)
            result['reportError'] = reason
            result['reportContract'] = dict(file=report, writer="write_report(status='completed', summary='...')",
                                          statuses=['completed', 'partial', 'failed'])
            result['nextAction'] = ('检查已保留的 stdout/stderr 和已有报告，修正脚本中的 write_report 调用或报告内容；'
                                    '只需标准输出时省略 reportFile。无需为恢复已有输出重新运行实验。')
            if result['success']:
                result.update(success=False, phase='report', error=reason)
    return result


def experiment_report(data):
    def invalid_constant(value):
        raise ValueError('实验报告不能包含非有限数字。')
    value = json.loads(data.decode('utf-8-sig'), parse_constant=invalid_constant)
    if not isinstance(value, dict) or value.get('status') not in ('completed', 'partial', 'failed'):
        raise ValueError('实验报告必须是包含 status=completed/partial/failed 的 JSON 对象。')
    result = dict(status=value['status'])
    for name in ('tested', 'matched'):
        if name in value:
            if type(value[name]) is not int or value[name] < 0 or value[name] > MAX_INT64:
                raise ValueError(f'报告 {name} 必须是非负整数。')
            result[name] = value[name]
    if 'tested' in result and result.get('matched', 0) > result['tested']:
        raise ValueError('报告 matched 不能超过 tested。')
    if 'summary' in value:
        if not isinstance(value['summary'], str):
            raise ValueError('报告 summary 必须是字符串。')
        result['summary'] = value['summary'][:600]
    if 'failures' in value:
        if not isinstance(value['failures'], list) or not all(isinstance(f, str) for f in value['failures']):
            raise ValueError('报告 failures 必须是字符串数组。')
        result['failureCount'] = len(value['failures'])
        result['failures'] = [failure[:160] for failure in value['failures'][:4]]
    return result


def run_process(command, workspace, request, environment=None):
    relative = request.get('workingDirectory', '.')
    directory = workspace if relative == '.' else safe(workspace, relative.replace('\\', '/'))
    directory.mkdir(parents=True, exist_ok=True)
    timeout = reference_number(request, 'timeoutSeconds', 120, 1, MAX_TIMEOUT_SECONDS)
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        process = subprocess.Popen(command, cwd=directory, stdin=subprocess.PIPE, stdout=out, stderr=err,
                                   env=environment, creationflags=CREATE_NO_WINDOW if os.name == 'nt' else 0,
                                   start_new_session=os.name != 'nt')
        started = time.monotonic()
        stdin = request.get('stdin', '').encode('utf-8')
        failure = None
        try:
            while True:
                try:
                    process.communicate(stdin, timeout=0.05)
                    break
                except subprocess.TimeoutExpired:
                    stdin = None
                    if os.fstat(out.fileno()).st_size + os.fstat(err.fileno()).st_size > MAX_PROCESS_OUTPUT_BYTES:
                        failure = '工具输出超过 1 MiB 限制。'
                        break
                    if time.monotonic() - started >= timeout:
                        failure = '工具执行超过时间限制。'
                        break
        finally:
            if process.poll() is None:
                if os.name == 'nt':
                    subprocess.run(['taskkill', '/PID', str(process.pid), '/T', '/F'], stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, creationflags=CREATE_NO_WINDOW)
                else:
                    import signal
                    os.killpg(process.pid, signal.SIGKILL)
                process.kill()
                process.wait()
        if os.fstat(out.fileno()).st_size + os.fstat(err.fileno()).st_size > MAX_PROCESS_OUTPUT_BYTES:
            failure = failure or '工具输出超过 1 MiB 限制。'
        out.seek(0); err.seek(0)
        stdout = out.read(MAX_PROCESS_OUTPUT_BYTES)
        stderr = err.read(MAX_PROCESS_OUTPUT_BYTES - len(stdout))
    return dict(success=failure is None and process.returncode == 0, exitCode=process.returncode,
                stdout=stdout.decode('utf-8', errors='replace'), stderr=stderr.decode('utf-8', errors='replace'),
                phase='run', timedOut=failure is not None and '时间' in failure, error=failure)


def run_tool(request):
    if os.name != 'nt':
        raise ValueError('工作区 EXE 和 Windows PowerShell 仅适用于 Windows。请使用 run_engine_python 或已登记的引擎组件。')
    request = resource_arguments(request)
    workspace = Path(request['workspace']).resolve()
    relative = request['executable']
    if relative == 'dotnet':
        raise ValueError('Rust 宿主不提供共享 .NET 运行时；分析逻辑请用 Python，解析器使用固定原生工具。')
    powershell = relative == 'powershell'
    if powershell:
        executable = Path(os.environ.get('SystemRoot', 'C:/Windows')) / 'System32/WindowsPowerShell/v1.0/powershell.exe'
    else:
        if not relative.lower().endswith('.exe'):
            raise ValueError('只能运行已准备的工作区 EXE 或 powershell；分析脚本请用 Python。')
        executable = safe(workspace, relative.replace('\\', '/'))
    arguments = request.get('arguments', [])
    if not isinstance(arguments, list) or len(arguments) > MAX_ARGUMENTS or not all(isinstance(value, str) for value in arguments) or sum(len(value.encode('utf-16-le')) // 2 for value in arguments) > MAX_ARGUMENTS_UTF16:
        raise ValueError('arguments 必须是最多 128 项的字符串数组。')
    if powershell:
        arguments = ['-NoLogo', '-NoProfile', '-NonInteractive', *arguments]
    return run_process([str(executable), *arguments], workspace, request)


def archive_component(request):
    sys.path[:0] = [str(Path(request['components']).parent), request['library']]
    from components import engine_archive
    payload = request['request']
    try:
        report = engine_archive.execute(payload)
    except Exception as error:
        report = dict(protocolVersion=1, success=False, component=payload['component'], error=str(error))
    manifest = Path(payload['responseFile'])
    manifest.parent.mkdir(parents=True, exist_ok=True)
    with manifest.open('x', encoding='utf-8', newline='\n') as stream:
        json.dump(report, stream, ensure_ascii=False)
    return dict(report, entries=report.get('entries', [])[:12])


def archive_template_probe(request):
    from importlib import import_module
    sys.path[:0] = [str(Path(request['components']).parent), request['library']]
    adapter = import_module('components.' + request['module'])
    result = adapter.execute(dict(operation='probe', sourceDirectory=request['root'],
                                  resourceFiles=request['files'], templateId=request.get('templateId')))
    if request.get('templateId') == 'qlie-pack31-imos':
        from components import qlie_samples
        uninstall = qlie_samples.inspect_uninstall_archive(Path(request['root']), request['files'])
        if uninstall is not None:
            result['uninstallArchive'] = uninstall
    return result


def archive_samples(request):
    sys.path.insert(0, request['library'])
    maximum_member = 2 << 20
    format_name = request['format']
    if format_name == 'Qlie':
        sys.path.insert(0, str(Path(request['components']).parent))
        from components import qlie_samples
        return qlie_samples.probe(request)
    archive = Path(request['archive'])
    output = Path(request['directory'])
    requested = request.get('members')
    if format_name in ('Ethornell', 'CatSystem', 'Yuris', 'NekoSDK', 'willplus-wsc') and requested is None:
        sys.path.insert(0, str(Path(request['components']).parent))
        from components import engine_archive
        return engine_archive.script_samples(format_name, archive, output, request.get('executables'))
    with archive.open('rb') as stream:
        if format_name == 'ArtemisAst':
            from python.archives import pfs
            index = pfs.read_index(stream, max_index_size=8 << 20)
            if index.version != 8:
                return dict(status='unsupported-version', version=index.version)
            entries = index.entries
            suffix = '.ast'
            target_size = 128 << 10
            version = index.version
            index_bytes = index.index_end + 4
        elif format_name == 'eagls-script' and requested is None:
            from python.archives import eagls
            from python.common.safety import Limits
            index_path = Path(request['index'])
            with index_path.open('rb') as source:
                index_data = source.read((2 << 20) + 1)
            if len(index_data) > 2 << 20:
                return dict(status='index-too-large')
            limits = Limits(max_entries=20_000)
            package_size = os.fstat(stream.fileno()).st_size
            layouts = []
            for long_offsets in (False, True):
                try:
                    _, members = eagls.read_index(
                        index_data, package_size, key=eagls.DEFAULT_INDEX_KEY,
                        long_offsets=long_offsets, limits=limits)
                    layouts.append((long_offsets, members))
                except ValueError:
                    continue
            if len(layouts) != 1:
                return dict(status='index-layout-unconfirmed')
            long_offsets, entries = layouts[0]
            suffix = '.dat'
            target_size = 32 << 10
            version = '64-bit-offsets' if long_offsets else '32-bit-offsets'
            index_bytes = len(index_data)
        else:
            raise ValueError('unsupported archive sample request')

        eligible = [entry for entry in entries
                    if entry.name.lower().endswith(suffix) and 0 < entry.size <= maximum_member]
        if requested is not None:
            # Preserve the archive name and entry names for adapter IDs during a repair.
            selected = {entry.name: entry for entry in eligible if entry.name in requested}
            if len(selected) != len(requested):
                return dict(status='member-unavailable')
            payloads = [(name, pfs.read_member(stream, index, selected[name],
                                             max_stored_size=maximum_member).data)
                        for name in requested]
            with (output / 'fixture.pfs').open('xb') as destination:
                destination.write(pfs.build(payloads, version=index.version,
                                            name_encoding=index.name_encoding))
            return dict(status='sampled')
        eligible.sort(key=lambda entry: (abs(entry.size - target_size), entry.name))
        samples = []
        for entry in eligible[:3]:
            if format_name == 'ArtemisAst':
                data = pfs.read_member(stream, index, entry, max_stored_size=maximum_member).data
            else:
                stream.seek(entry.offset)
                data = stream.read(entry.size)
                if len(data) != entry.size:
                    raise ValueError('SCPACK member is truncated')
            path = f'{len(samples)}{suffix}'
            with (output / path).open('xb') as destination:
                destination.write(data)
            samples.append(dict(member=entry.name, path=path, bytes=len(data)))
    return dict(status='sampled' if samples else 'no-script-member',
                version=version, indexBytes=index_bytes, samples=samples,
                memberBytesRead=sum(sample['bytes'] for sample in samples))


def system_ansi_code_page():
    if os.name != 'nt':
        return None
    import ctypes
    return ctypes.windll.kernel32.GetACP()


def launch_text_sample(root, relative, fallback, tail=False):
    try:
        with safe(root, relative).open('rb') as stream:
            total = os.fstat(stream.fileno()).st_size
            size = min(total, 4096)
            header = stream.read(3)
            unicode = 'utf-16-le' if header.startswith(b'\xff\xfe') else 'utf-16-be' if header.startswith(b'\xfe\xff') else None
            offset = total - size if tail else 0
            if unicode and offset % 2:
                offset += 1
                size -= 1
            stream.seek(offset)
            data = stream.read(size)
        if not unicode and offset > 0 and b'\n' in data:
            data = data.split(b'\n', 1)[1]
        encoding = ('utf-16' if unicode == 'utf-16-le' else 'utf-16BE') if unicode else 'utf8'
        try:
            content = data.decode(unicode, errors='replace') if unicode else data.decode('utf-8', errors='strict')
            content = content.lstrip('\ufeff')
        except UnicodeDecodeError:
            if fallback is None:
                return dict(path=relative, encoding='unknown', content='', truncated=total > size,
                            error='编码未确认，请用 read_file 指定编码读取。')
            content = data.decode('cp' + str(fallback), errors='replace')
            encoding = f'cp{fallback} (inferred; verify if garbled)'
        units = content.encode('utf-16-le', errors='surrogatepass')
        truncated = total > size or len(units) > 2400
        if len(units) > 2400:
            units = units[-2400:] if tail else units[:2400]
            content = units.decode('utf-16-le', errors='replace')
        return dict(path=relative, encoding=encoding, content=content, truncated=truncated, error=None)
    except (OSError, LookupError, ValueError) as error:
        return dict(path=relative, encoding='unknown', content='', truncated=False, error=str(error))


def inspect_game_launch(request):
    from itertools import islice
    from xml.etree import ElementTree
    from xml.parsers import expat
    root = Path(request['root']).resolve()
    files = list(islice((path for path in iter_files(root)
                         if not path.relative_to(root).as_posix().lower().startswith('.avg-translator/')), MAX_LAUNCH_SCAN_FILES + 1))
    partial = len(files) > MAX_LAUNCH_SCAN_FILES
    files = [path.relative_to(root).as_posix() for path in files[:MAX_LAUNCH_SCAN_FILES]]
    profiles = []
    candidates = [path for path in files if path.lower().endswith('.exe' + LE_CONFIG_SUFFIX)]
    partial |= len(candidates) > 8
    for relative in candidates[:8]:
        executable = relative[:-len(LE_CONFIG_SUFFIX)]
        record = dict(path=relative, executable=executable, executableExists=False,
                      location=None, runAsAdmin=None, runWithSuspend=None, error=None)
        try:
            record['executableExists'] = safe(root, executable).is_file()
            with safe(root, relative).open('rb') as stream:
                data = stream.read(MAX_LE_CONFIG_BYTES + 1)
            if len(data) > MAX_LE_CONFIG_BYTES:
                raise ValueError('转区配置超过 32 KB，请单独检查。')
            # Expat rejects DTDs before ElementTree can resolve internal entities.
            parser = expat.ParserCreate()
            def reject_dtd(*_):
                raise ValueError('转区配置不允许 DTD 或实体声明。')
            parser.StartDoctypeDeclHandler = reject_dtd
            parser.ExternalEntityRefHandler = reject_dtd
            parser.Parse(data, True)
            document = ElementTree.fromstring(data)
            profile = document.find('./Profiles/Profile') if document.tag == 'LEConfig' else None
            if profile is None:
                raise ValueError('未找到 Locale Emulator 配置项。')
            def value(name):
                node = profile.find(name)
                return ''.join(node.itertext()).strip() if node is not None else None
            def flag(name):
                text = value(name)
                return text.lower() == 'true' if text is not None and text.lower() in ('true', 'false') else None
            record.update(location=value('Location'), runAsAdmin=flag('RunAsAdmin'), runWithSuspend=flag('RunWithSuspend'))
        except (OSError, ValueError, ElementTree.ParseError, expat.ExpatError) as error:
            record['error'] = str(error)
        profiles.append(record)
    code_page = system_ansi_code_page()
    fallback = 932 if any(profile['executableExists'] and profile['location'] == 'ja-JP' for profile in profiles) else code_page
    order = lambda path: (path.count('/'), path)
    scripts = sorted((path for path in files if Path(path).suffix.lower() in ('.cmd', '.bat', '.ps1')), key=order)
    logs = sorted((path for path in files if Path(path).name.lower() in ('errorlog.txt', 'error.log', 'error.txt')), key=order)
    partial |= len(scripts) > 4 or len(logs) > 2
    return dict(systemAnsiCodePage=code_page, localeProfiles=profiles,
                launchScripts=[launch_text_sample(root, path, fallback) for path in scripts[:4]],
                errorLogs=[launch_text_sample(root, path, fallback, tail=True) for path in logs[:2]], partial=partial)


def decode_reference_html(request):
    source = Path(request['source'])
    if source.stat().st_size > MAX_REFERENCE_BYTES:
        raise ValueError('资料响应超过 8 MiB。')
    content = source.read_bytes().decode('utf-8', errors='replace')
    content = re.sub(r'<(script|style)\b[^>]*>[\s\S]*?</\1>', '', content, flags=re.I)
    content = re.sub(r'<[^>]+>', ' ', content)

    def entity(match):
        value = match.group(1)
        if value.startswith('#'):
            hexadecimal = value[1:2] in ('x', 'X')
            digits = (value[2:] if hexadecimal else value[1:]).lstrip('0') or '0'
            if len(digits) > (6 if hexadecimal else 7):
                return match.group(0)
            number = int(digits, 16 if hexadecimal else 10)
            return chr(number) if 0 <= number <= 0x10ffff and not 0xd800 <= number <= 0xdfff else match.group(0)
        number = 39 if value == 'apos' else name2codepoint.get(value)
        return chr(number) if number is not None else match.group(0)

    content = re.sub(r'&(#(?:[xX][0-9a-fA-F]+|[0-9]+)|[a-zA-Z][a-zA-Z0-9]+);', entity, content)
    content = re.sub(r'[ \t]{2,}', ' ', content)
    Path(request['output']).write_text(content, encoding='utf-8', newline='')
    return dict(characters=len(content.encode('utf-16-le')) // 2)


def execute(request):
    operation = request['operation']
    if operation == 'inspect_patch_font':
        from importlib import import_module
        import struct
        import zlib
        sys.path[:0] = [str(Path(request['components']).parent), request['library']]
        from components.sfnt import CHINESE_PROBE
        characters = request.get('characters', '')
        if request.get('probeLanguage') is not None:
            lang = request['probeLanguage'].strip().casefold().replace('_', '-')
            if lang not in ('简体中文', '中文（简体）', '中文(简体)', 'simplified chinese',
                            'chinese (simplified)', 'zh-cn', 'zh-sg', 'zh-hans') and not lang.startswith('zh-hans-'):
                return None
            characters = CHINESE_PROBE
        for candidate in request['candidates']:
            reader = import_module('components.' + candidate['reader'])
            try:
                path = Path(candidate['path'])
                inspect_staged = getattr(reader, 'inspect_staged', None)
                if inspect_staged and 'stagedFiles' in request:
                    report = inspect_staged(path, candidate['name'], request['stagedFiles'],
                                            request['gameDirectory'], characters)
                else:
                    report = reader.inspect(path, request.get('files', []), characters)
            except (ValueError, OSError, struct.error, zlib.error):
                continue
            if report:
                return dict(report, resource=candidate['name'])
        return None
    if operation == 'inspect_dialogue_font':
        sys.path[:0] = [str(Path(request['components']).parent), request['library']]
        from components import dialogue_font
        return dialogue_font.inspect(request)
    if operation == 'list_files': return list_files(request)
    if operation == 'archive_component': return archive_component(request)
    if operation == 'archive_template_probe': return archive_template_probe(request)
    if operation == 'qlie_patch_copies':
        from contextlib import ExitStack
        sys.path[:0] = [str(Path(request['components']).parent), request['library']]
        from components import qlie_pack_adapter as pack
        with ExitStack() as stack:
            install = pack.locate(Path(request['source']), {}, request['resources'], stack)
            with open(request['samplesFile'], encoding='utf-8') as stream:
                additions = pack.patch_copies(install, json.load(stream))
        with open(request['output'], 'w', encoding='utf-8') as stream:
            json.dump(additions, stream, ensure_ascii=False)
        return {}
    if operation == 'qlie_display':
        sys.path[:0] = [str(Path(request['components']).parent), request['library']]
        from components import qlie_display
        return qlie_display.verify(request)
    if operation == 'archive_samples': return archive_samples(request)
    if operation == 'inspect_game_launch': return inspect_game_launch(request)
    if operation == 'decode_reference_html': return decode_reference_html(request)
    if operation == 'builtin_sources': return builtin_sources(request)
    if operation == 'read_file': return read_file(request)
    if operation == 'search_text': return search_text(request)
    if operation == 'library': return library(request)
    if operation == 'search_engine_references': return search_engine_references(request)
    if operation == 'inspect_engine_reference': return inspect_engine_reference(request)
    if operation == 'prepare_siglus': return prepare_siglus(request)
    if operation == 'prepare_siglus_zip': return prepare_siglus_zip(request)
    if operation == 'run': return run(request)
    if operation == 'run_tool': return run_tool(request)
    if operation == 'syntax':
        for path in request['files']:
            ast.parse(Path(path).read_text(encoding='utf-8-sig'), filename=path)
        return dict(passed=True)
    raise ValueError('未知辅助操作：' + operation)


def main():
    try:
        result = execute(json.load(sys.stdin))
        print(json.dumps(dict(success=True, result=result), ensure_ascii=False))
    except Exception as error:
        print(json.dumps(dict(success=False, error=str(error), errorType=type(error).__name__, traceback=traceback.format_exc()[-4000:]), ensure_ascii=False))


if __name__ == '__main__':
    main()
