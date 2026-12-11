"""Process decoded SCN members in order using independent Python interpreters."""

from collections import deque
import os
import sys


MAX_WORKERS = 4
MAX_INPUT_BYTES = 32 << 20


def map_scene_tasks(worker, tasks, count):
    """Yield results in order from (volume, name, decoded bytes, ...) tasks.

    Use a worker in an importable module. Initialize custom parser rules in
    that module or in the worker itself so every interpreter uses them.
    """
    if count <= 1:
        yield from map(worker, tasks)
        return
    try:
        from concurrent.futures import InterpreterPoolExecutor
    except ImportError:
        yield from map(worker, tasks)
        return
    workers = min(MAX_WORKERS, count, os.process_cpu_count() or 1)
    if workers <= 1:
        yield from map(worker, tasks)
        return

    # Each interpreter needs the package and pinned reference ZIP import roots.
    paths = [os.fsdecode(path) for path in sys.path]
    initializer = f'import sys\nsys.dont_write_bytecode = True\nsys.path[:] = {paths!r}'
    # Queue another wave of jobs so a slow first result can overlap later jobs.
    max_pending = 2 * workers
    pending = deque()
    pending_bytes = 0
    with InterpreterPoolExecutor(max_workers=workers, initializer=exec, initargs=(initializer,)) as pool:
        try:
            for task in tasks:
                size = len(task[2])
                while pending and (len(pending) == max_pending or pending_bytes + size > MAX_INPUT_BYTES):
                    future, submitted_size = pending.popleft()
                    pending_bytes -= submitted_size
                    yield future.result()
                pending.append((pool.submit(worker, task), size))
                pending_bytes += size
            while pending:
                future, _ = pending.popleft()
                yield future.result()
        finally:
            for future, _ in pending:
                future.cancel()
