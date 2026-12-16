"""Run an optional adapter sampler under the normal isolated Python host."""
from contextlib import redirect_stdout
import json
from pathlib import Path
import sys


if __name__ == "__main__":
    request = json.load(sys.stdin)
    package = Path(request["adapterDirectory"])
    request.update(adapterDirectory=package, resourcePaths=resource_paths)
    sys.path.insert(0, str(Path(__file__).parent))
    from measures.bitmap_font_style import compare_styles

    with redirect_stdout(sys.stderr):
        sys.path[:0] = [str(package / "src"), str(package)]
        from bitmap_font_samples import sample_cells
        reports = compare_styles(sample_cells(request))
    print(json.dumps(reports, ensure_ascii=False, allow_nan=False, separators=(",", ":")))
