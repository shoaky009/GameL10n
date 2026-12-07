"""UnityFS workspace component calls around a v22 serialized TextAsset."""
import json
from pathlib import Path
import runpy
import shutil
import struct
import tempfile
import unittest
import zipfile

from test_unity_serialized_file import ROOT, SerializedFile, container, text_payload


HOST_RUN = runpy.run_path(str(Path(__file__).with_name('host.py')))['run']
PREFIX = b'game wrapper\xfe\x00'
SIDECAR = b'\x80\xfdresource-stream\0'


def bundle(asset, info_hash=bytes(16)):
    """v6 with a trailing node table and small literal-only LZ4 blocks."""
    nodes = [('CAB-story', asset, 4), ('CAB-story.resS', SIDECAR, 0)]
    stream = asset + SIDECAR
    blocks = [stream[pos:pos + 12] for pos in range(0, len(stream), 12)]
    packed = b''.join(bytes([len(block) << 4]) + block for block in blocks)
    info = bytearray(info_hash + struct.pack('>I', len(blocks)))
    for block in blocks:
        info += struct.pack('>IIH', len(block), len(block) + 1, 2)
    info += struct.pack('>I', len(nodes))
    offset = 0
    for path, data, flags in nodes:
        info += struct.pack('>qqI', offset, len(data), flags) + path.encode() + b'\0'
        offset += len(data)
    header = b'UnityFS\0' + struct.pack('>I', 6) + b'5.x.x\x005.6.5f1\0'
    size = len(header) + 20 + len(packed) + len(info)
    return PREFIX + header + struct.pack('>qIII', size, len(info), len(info), 0xc0) + packed + info


class UnityFSBundleTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        tools = self.root / 'src/tools'
        tools.mkdir(parents=True)
        shutil.copyfile(ROOT / 'adapters/unity/bundle.py', tools / 'unityfs_bundle.py')
        shutil.copyfile(ROOT / 'third_party/GalGameReverse/unityfs.py', tools / 'unityfs.py')
        self.asset, _ = container([(101, 49, text_payload('opening', '日本語'.encode())),
                                   (102, 28, b'opaque image bytes')])

    def call(self, operation, source='original.bundle', expect_error=None, **args):
        result = HOST_RUN(dict(workspace=str(self.root), script='src/tools/unityfs_bundle.py',
                               stdin=json.dumps(dict(operation=operation, input=source, **args))))
        if expect_error is not None:
            self.assertFalse(result['success'], result)
            self.assertIn(expect_error, result['stderr'])
            return
        self.assertTrue(result['success'], result)
        return json.loads(result['stdout'])

    def test_prefixed_compressed_bundle_round_trips_a_variable_length_text_asset(self):
        raw = bundle(self.asset)
        source = self.root / 'original.bundle'
        source.write_bytes(raw)
        first = self.call('inspect', limit=1)
        self.assertEqual((first['prefixBytes'], first['nodeCount'], first['more']), (len(PREFIX), 2, True))
        self.assertEqual(first['nodes'], [dict(path='CAB-story', size=len(self.asset), flags=4)])
        second = self.call('inspect', offset=1, limit=1)
        self.assertFalse(second['more'])
        self.assertEqual(second['nodes'], [dict(path='CAB-story.resS', size=len(SIDECAR), flags=0)])

        self.call('extract', node='CAB-story', output='opening.assets')
        extracted = self.root / 'opening.assets'
        self.assertEqual(extracted.read_bytes(), self.asset)
        text = SerializedFile(extracted)
        self.assertEqual(text.text_asset(101).script, '日本語'.encode())
        translation = '这一句比原文更长。'.encode()
        (self.root / 'changed.assets').write_bytes(text.rebuild_text_assets({101: translation}))
        self.call('rebuild', replacements={'CAB-story': 'changed.assets'}, output='patch.bundle')
        self.assertTrue((self.root / 'patch.bundle').read_bytes().startswith(PREFIX + b'UnityFS\0'))
        self.call('extract', 'patch.bundle', node='CAB-story', output='readback.assets')
        rebuilt = SerializedFile(self.root / 'readback.assets')
        self.assertEqual(rebuilt.text_asset(101).script, translation)
        self.assertEqual(rebuilt.raw(102), text.raw(102))
        self.call('extract', 'patch.bundle', node='CAB-story.resS', output='sidecar')
        self.assertEqual((self.root / 'sidecar').read_bytes(), SIDECAR)
        self.assertEqual(source.read_bytes(), raw)

    def test_nonzero_data_hash_allows_identical_bytes_and_rejects_changed_content(self):
        raw = bundle(self.asset, bytes(range(16)))
        (self.root / 'original.bundle').write_bytes(raw)
        (self.root / 'sidecar').write_bytes(SIDECAR)
        self.call('rebuild', replacements={'CAB-story.resS': 'sidecar'}, output='roundtrip.bundle')
        self.assertEqual((self.root / 'roundtrip.bundle').read_bytes(), raw)
        (self.root / 'sidecar').write_bytes(b'changed')
        self.call('rebuild', replacements={'CAB-story.resS': 'sidecar'}, output='invalid.bundle',
                  expect_error='nonzero data hash')
        self.assertFalse((self.root / 'invalid.bundle').exists())

    def test_pinned_module_and_copied_component_share_noop_and_budgets(self):
        tools = ROOT / 'third_party/engine-tools'
        pin = json.loads((tools / 'current.json').read_bytes())
        library = tools / 'references' / pin['revision'] / 'library.zip'
        with zipfile.ZipFile(library) as archive:
            self.assertEqual(archive.read('python/archives/unityfs.py'),
                             (self.root / 'src/tools/unityfs.py').read_bytes())
        raw = bundle(self.asset, bytes(range(16)))[len(PREFIX):]
        (self.root / 'original.bundle').write_bytes(raw)
        script = """from pathlib import Path
from python.archives import unityfs
from python.common.binary import FormatError
from tools import unityfs as component

assert unityfs.FormatError is FormatError
assert (unityfs.MAX_READ, unityfs.MAX_REBUILD) == (component.MAX_READ, component.MAX_REBUILD)
data = Path('original.bundle').read_bytes()
_, _, contents = unityfs.read_bundle(data)
assert unityfs.rebuild(data, {'CAB-story': contents['CAB-story']}) == data
"""
        result = HOST_RUN(dict(workspace=str(self.root), library=str(library),
                               script='work/readback.py', content=script))
        self.assertTrue(result['success'], result)


if __name__ == '__main__':
    unittest.main()
