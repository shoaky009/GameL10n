"""Unity SerializedFile v22, preserving type tables and object identities.

This handles ordinary serialized assets, not UnityFS bundles. Object payloads
are opaque unless an adapter supplies a verified replacement.
"""
from dataclasses import dataclass
from collections import Counter
from contextlib import ExitStack, contextmanager
from io import BytesIO
from pathlib import Path
import json
import mmap
import struct
import sys


class Reader:
    def __init__(self, data, position=0, end=None):
        self.data, self.pos = data, position
        self.base = 0 if end is None else position
        self.end = len(data) if end is None else end

    def take(self, size):
        if size < 0 or self.pos + size > self.end:
            raise ValueError(f"序列化字段越界 @{self.pos} + {size}")
        result = self.data[self.pos:self.pos + size]
        self.pos += size
        return result

    def skip(self, size):
        if size < 0 or self.pos + size > self.end:
            raise ValueError(f"序列化字段越界 @{self.pos} + {size}")
        self.pos += size

    def number(self, fmt):
        return struct.unpack('<' + fmt, self.take(struct.calcsize('<' + fmt)))[0]

    def i32(self):
        return self.number('i')

    def align(self, boundary=4):
        self.skip((self.base - self.pos) % boundary)

    def cstring(self):
        end = self.data.find(b'\0', self.pos, self.end)
        if end < 0:
            raise ValueError('序列化字符串缺少终止符')
        result = self.take(end - self.pos).decode('utf-8')
        self.skip(1)
        return result

    def string(self, max_bytes=None):
        size = self.i32()
        if max_bytes is not None and size > max_bytes:
            raise ValueError('Unity 对象名称超出范围')
        result = self.take(size).decode('utf-8')
        self.align()
        return result

    def boolean(self):
        value = self.i32()
        if value not in (0, 1):
            raise ValueError('序列化布尔字段不匹配')
        return value

    def count(self, stride=1):
        value = self.i32()
        if value < 0 or value * stride > self.end - self.pos:
            raise ValueError('序列化数组越界')
        return value

    def array(self, stride):
        self.skip(self.count(stride) * stride)

    def ptr(self):
        return self.i32(), self.number('q')


def unity_string(value):
    raw = value.encode('utf-8')
    return struct.pack('<i', len(raw)) + raw + bytes((-len(raw)) % 4)


@dataclass(frozen=True)
class Object:
    path_id: int
    class_id: int
    start: int
    size: int
    offset_field: int


@dataclass(frozen=True)
class TextAsset:
    object: Object
    name: str
    script: bytes
    raw: bytes
    script_offset: int
    tail_offset: int

    def replace_script(self, script):
        if not isinstance(script, bytes):
            raise TypeError('TextAsset 内容必须为 bytes，编码由适配器确认')
        if script == self.script:
            return self.raw
        return (self.raw[:self.script_offset] + struct.pack('<i', len(script))
                + script + bytes((-len(script)) % 4) + self.raw[self.tail_offset:])


class SerializedFile:
    @classmethod
    @contextmanager
    def open(cls, path):
        """Map metadata and selected objects while retaining a stream for bulk copies."""
        with Path(path).open('rb') as source, mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as data:
            asset = cls(path, data=data)
            asset._source = source
            yield asset

    def __init__(self, path, *, data=None):
        self.path = Path(path)
        self._source = None
        self.data = self.path.read_bytes() if data is None else data
        raw = self.data
        if len(raw) < 64 or struct.unpack_from('>I', raw, 8)[0] != 22 or raw[16] != 0:
            raise ValueError('仅支持小端 Unity SerializedFile v22')
        metadata_size, file_size, self.data_offset = struct.unpack_from('>IQQ', raw, 20)
        if file_size != len(raw) or not 48 + metadata_size <= self.data_offset <= len(raw):
            raise ValueError('Unity 文件头边界不匹配')
        r = Reader(raw, 48, 48 + metadata_size)
        self.unity_version = r.cstring()
        r.i32()  # build target
        tree = r.number('B')
        if tree not in (0, 1):
            raise ValueError('Unity 类型树标记无效')

        def read_type(reference=False):
            class_id = r.i32()
            r.skip(1)
            script_index = r.number('h')
            if class_id == 114 or (reference and script_index >= 0):
                r.skip(16)
            r.skip(16)
            if tree:
                nodes = r.count(32)
                size = r.i32()
                r.skip(nodes * 32)
                r.skip(size)
                if reference:
                    for _ in range(3):
                        r.cstring()
                else:
                    r.array(4)
            return class_id

        types = [read_type() for _ in range(r.count(23))]
        self.objects = {}
        count = r.count(24)
        self._table_start = r.pos
        for _ in range(count):
            r.align()
            pid = r.number('q')
            offset_field = r.pos
            start = r.number('q') + self.data_offset
            size = r.number('I')
            type_id = r.i32()
            if pid in self.objects or not 0 <= type_id < len(types) or start < self.data_offset or start + size > len(raw):
                raise ValueError('Unity 对象表无效或重复')
            self.objects[pid] = Object(pid, types[type_id], start, size, offset_field)
        self._table_end = r.pos
        for _ in range(r.count(12)):
            r.i32()
            r.align()
            r.skip(8)
        self.externals = []
        for _ in range(r.count(22)):
            r.cstring()
            r.skip(20)
            self.externals.append(r.cstring())
        for _ in range(r.count(23)):
            read_type(True)
        r.cstring()
        if r.pos != 48 + metadata_size:
            raise ValueError('Unity 元数据长度不匹配')
        last = self.data_offset
        for obj in sorted(self.objects.values(), key=lambda item: item.start):
            if obj.start < last:
                raise ValueError('Unity 对象数据重叠')
            last = obj.start + obj.size

    def raw(self, obj):
        if isinstance(obj, int):
            obj = self.objects[obj]
        return self.data[obj.start:obj.start + obj.size]

    def text_asset(self, obj):
        if isinstance(obj, int):
            obj = self.objects[obj]
        if obj.class_id != 49:
            raise ValueError('指定对象不是 TextAsset')
        raw = self.raw(obj)
        reader = Reader(raw)
        name = reader.string()
        script_offset = reader.pos
        script = reader.take(reader.i32())
        reader.align()
        return TextAsset(obj, name, script, raw, script_offset, reader.pos)

    def text_assets(self):
        for obj in self.objects.values():
            if obj.class_id == 49:
                yield self.text_asset(obj)

    def _changed_text_assets(self, replacements):
        changed = {}
        for pid, script in replacements.items():
            asset = self.text_asset(pid)
            payload = asset.replace_script(script)
            if payload != asset.raw:
                changed[pid] = payload
        return changed

    def rebuild_text_assets(self, replacements):
        return self._rebuilt_bytes(self._changed_text_assets(replacements))

    def rebuild_text_assets_to_file(self, output, replacements):
        """Create a new file. Use SerializedFile.open to keep unchanged data off the heap."""
        changed = self._changed_text_assets(replacements)
        output = Path(output)
        output.parent.mkdir(parents=True, exist_ok=True)
        target = output.open('xb')
        try:
            with target:
                self._write(target, changed)
        except BaseException:
            output.unlink(missing_ok=True)
            raise

    def rebuild(self, replacements):
        changed = {pid: value for pid, value in replacements.items() if value != self.raw(pid)}
        return self._rebuilt_bytes(changed)

    def _rebuilt_bytes(self, changed):
        if not changed:
            return self.data if self._source is None else bytes(self.data)
        with BytesIO() as output:
            self._write(output, changed)
            return output.getvalue()

    def _blocks(self, start, end):
        if start == end:
            return
        if self._source is None:
            yield memoryview(self.data)[start:end]
            return
        # Reading from the stream keeps a large opaque payload out of the mapped working set.
        self._source.seek(start)
        while start < end:
            block = self._source.read(min(end - start, 1 << 20))
            if not block:
                raise ValueError('Unity 资源复制时提前结束')
            yield block
            start += len(block)

    def _copy(self, output, start, end):
        for block in self._blocks(start, end):
            output.write(block)

    def _write(self, output, changed):
        if not changed:
            self._copy(output, 0, len(self.data))
            return
        self._copy(output, 0, self.data_offset)
        # Buffer only the object table so offset fixes require a single backward write.
        table = bytearray(memoryview(self.data)[self._table_start:self._table_end])
        previous = self.data_offset
        for obj in sorted(self.objects.values(), key=lambda item: item.start):
            # Preserve opaque inter-object bytes, then satisfy the original alignment.
            if any(any(block) for block in self._blocks(previous, obj.start)):
                self._copy(output, previous, obj.start)
            output.write(bytes((obj.start - output.tell()) % 8))
            start = output.tell()
            previous = obj.start + obj.size
            if obj.path_id in changed:
                output.write(changed[obj.path_id])
            else:
                self._copy(output, obj.start, previous)
            struct.pack_into('<qI', table, obj.offset_field - self._table_start,
                             start - self.data_offset, output.tell() - start)
        self._copy(output, previous, len(self.data))
        size = output.tell()
        output.seek(24)
        output.write(struct.pack('>Q', size))
        output.seek(self._table_start)
        output.write(table)


def script_name(asset, obj):
    r = Reader(asset.data, obj.start, obj.start + obj.size)
    r.skip(r.i32())  # m_Name
    r.align()
    r.skip(20)  # execution order and properties hash
    cls, namespace = r.string(65536), r.string(65536)
    return namespace + '.' + cls


def external_asset(paths, source, external):
    name = external.replace('\\', '/').rsplit('/', 1)[-1]
    near = (Path(source).parent / name).as_posix().casefold()
    matches = [p for p in paths if p.replace('\\', '/').casefold() == near]
    if not matches:
        matches = [p for p in paths if Path(p).name.casefold() == name.casefold()]
    return matches[0] if len(matches) == 1 else None


class UnitySet:
    def __init__(self, root, paths):
        self.assets = {path: SerializedFile(Path(root) / path) for path in paths}
        self.scripts = {}
        for path, asset in self.assets.items():
            scripts = self.scripts[path] = {}
            for obj in asset.objects.values():
                if obj.class_id == 115:
                    scripts[obj.path_id] = script_name(asset, obj)

    def resolve(self, source, file_id):
        if file_id == 0:
            return source
        externals = self.assets[source].externals
        if not 1 <= file_id <= len(externals):
            raise ValueError('Unity 外部引用索引错误')
        external = externals[file_id - 1]
        match = external_asset(self.assets, source, external)
        if match is None:
            raise ValueError('缺少或有歧义的 Unity 依赖：' + external)
        return match

    def script(self, path, raw):
        if len(raw) < 28:
            return ''
        file_id, pid = struct.unpack_from('<iq', raw, 16)
        return self.scripts[self.resolve(path, file_id)].get(pid, '')


LOCALIZATION_TYPES = {
    'UnityEngine.Localization.Tables.StringTable', 'UnityEngine.Localization.Tables.SharedTableData',
    'Utage.AdvImportBook', 'Utage.AdvChapterData',
}


def probe(path, *, query='', offset=0, limit=8, dependencies=()):
    """Read v22 metadata and object prefixes; explicit dependencies supply MonoScript identities."""
    if not isinstance(query, str) or len(query) > 256:
        raise ValueError('query 必须为至多 256 字符的名称查询')
    if type(offset) is not int or offset < 0 or type(limit) is not int or not 1 <= limit <= 32:
        raise ValueError('offset 必须为非负整数，limit 必须为 1..32')
    if not isinstance(dependencies, (list, tuple)) or len(dependencies) > 16:
        raise ValueError('dependencies 需要至多 16 个显式资源路径')
    source = str(Path(path).resolve())
    paths = dict.fromkeys([source, *(str(Path(dep).resolve()) for dep in dependencies)])
    with ExitStack() as stack:
        metadata_bytes = 0
        assets = {}
        scripts = {}
        unreadable_scripts = 0
        for filename in paths:
            stream = stack.enter_context(open(filename, 'rb'))
            head = stream.read(48)
            if len(head) != 48:
                raise ValueError('Unity 文件头截断')
            metadata_bytes += struct.unpack_from('>I', head, 20)[0]
            if metadata_bytes > 64 << 20:
                raise ValueError('Unity 元数据截断或超过 64 MiB')
            data = stack.enter_context(mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ))
            assets[filename] = serialized = SerializedFile(filename, data=data)
            for obj in serialized.objects.values():
                if obj.class_id == 115:
                    try:
                        scripts[filename, obj.path_id] = script_name(serialized, obj)
                    except ValueError:
                        # A different MonoScript layout does not invalidate independent TextAssets.
                        unreadable_scripts += 1
        result = _probe_objects(source, assets, scripts, query, offset, limit)
        result['unreadableMonoScriptCount'] = unreadable_scripts
        return result


def _probe_objects(source, assets, scripts, query, offset, limit):
    asset = assets[source]
    selected = []
    count = matches = 0
    missing = set()
    typed = {}
    resolved = {0: source}
    for index, external in enumerate(asset.externals, 1):
        resolved[index] = external_asset(assets, source, external)
    for obj in asset.objects.values():
        if obj.class_id == 49:
            count += 1
            r = Reader(asset.data, obj.start, obj.start + obj.size)
            name = r.string(65536)
            size = r.i32()
            if size < 0 or r.pos + size > obj.start + obj.size:
                raise ValueError('TextAsset 脚本越界')
            if query.casefold() in name.casefold():
                if offset <= matches < offset + limit:
                    selected.append(dict(pathId=obj.path_id, name=name[:256], scriptBytes=size))
                matches += 1
        elif obj.class_id == 114 and obj.size >= 28:
            file_id, pid = struct.unpack_from('<iq', asset.data, obj.start + 16)
            cls = scripts.get((resolved.get(file_id), pid))
            if cls in LOCALIZATION_TYPES:
                group = typed.setdefault(cls, dict(count=0, samplePathIds=[]))
                group['count'] += 1
                if len(group['samplePathIds']) < 4:
                    group['samplePathIds'].append(obj.path_id)
            elif resolved.get(file_id) is None and 1 <= file_id <= len(asset.externals):
                missing.add(asset.externals[file_id - 1])
    return dict(status='matched', matched=True, format='unity-serialized-file',
                serializedVersion=22, unityVersion=asset.unity_version,
                objectCount=len(asset.objects),
                classCounts=dict(Counter(obj.class_id for obj in asset.objects.values())),
                textAssetCount=count, totalMatches=matches, offset=offset, localizationObjects=typed,
                unresolvedDependencyCount=len(missing), unresolvedDependencies=sorted(missing)[:16],
                nextOffset=min(matches, offset + len(selected)),
                more=offset + len(selected) < matches, textAssets=selected,
                scope='仅确认容器与 TextAsset 字节布局，不确认文本语义、MonoBehaviour 或游戏运行。')


def main():
    try:
        request = json.load(sys.stdin)
        if not isinstance(request, dict) or request.get('operation', 'probe') != 'probe':
            raise ValueError('仅支持 probe 操作')
        result = probe(request['input'], query=request.get('query', ''),
                       offset=request.get('offset', 0), limit=request.get('limit', 8),
                       dependencies=request.get('dependencies', []))
    except (ValueError, KeyError, TypeError) as error:
        result = dict(status='rejected', matched=False, error=str(error))
    except OSError as error:
        print(json.dumps(dict(status='error', matched=False, error=str(error)), ensure_ascii=False))
        return 1
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
