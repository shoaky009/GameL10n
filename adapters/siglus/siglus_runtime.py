"""Prepare the installed Siglus archive and its native runtime entry."""
import os
from pathlib import Path
import zipfile

from ..components.engine_archive import checked_path

MAX_NATIVE_MODULE_BYTES = 8 << 20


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
            if len(data) > MAX_NATIVE_MODULE_BYTES: raise ValueError('Siglus 原生加速模块大小异常。')
        native = checked_path((root / 'native').resolve() / name)
        native.parent.mkdir(parents=True, exist_ok=True)
        if native.exists() and native.read_bytes() != data:
            raise ValueError('Siglus 原生加速模块内容已变化。')
        if not native.exists(): native.write_bytes(data)
    entry = root / 'adapter.py'
    content = b'import sys\nfrom gamel10n_siglus import main\nsys.exit(main())\n'
    if entry.exists() and entry.read_bytes() != content: raise ValueError('共享 Siglus 入口已变化。')
    if not entry.exists(): entry.write_bytes(content)
    return dict(request['reference'], entry=str(entry), library=str(target))
