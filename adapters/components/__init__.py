"""Expose the same component module names used by generated adapters."""
from pathlib import Path

_root = Path(__file__).resolve().parent
__path__.extend(str(_root / group) for group in ('shared', 'kirikiri', 'qlie'))
