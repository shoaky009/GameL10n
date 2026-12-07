"""Select the library used by adapter tests and by the pinned-library packager."""
import json
import os
from pathlib import Path


def reference_library():
    if candidate := os.environ.get("GAMEL10N_TEST_REFERENCE_LIBRARY"):
        return Path(candidate)
    tools = Path(__file__).resolve().parents[3] / "third_party/engine-tools"
    pin = json.loads((tools / "current.json").read_bytes())
    return tools / "references" / pin["revision"] / "library.zip"
