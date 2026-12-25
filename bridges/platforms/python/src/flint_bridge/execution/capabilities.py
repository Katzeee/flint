"""What a host supplies so the core can execute its code."""

from dataclasses import dataclass
from typing import Optional


class ExecutionError(RuntimeError):
    """Failure reported by a host runtime during prepare or run.

    Custom executors targeting non-Python runtimes raise this to pass the target
    runtime's error code, message, and stack trace directly to the Bridge core
    without substituting the adapter's Python traceback.
    """

    def __init__(self, message: str, *, traceback: str = "", code: Optional[str] = None):
        super().__init__(str(message))
        self.message = str(message)
        self.traceback = "" if traceback is None else str(traceback)
        self.code = code


@dataclass(frozen=True)
class ExecutionCapabilities:
    """``executor.run(prepared_result, out, err)`` executes code; an optional
    ``executor.prepare(request)`` turns the request into the prepared result,
    which defaults to the request itself. Either may return a
    ``concurrent.futures.Future`` to complete later. ``scheduler.post(callback)``
    runs callbacks on the host's execution thread, and ``scheduler.close()``
    ends it after the Bridge is released. ``runtime_version`` names the target
    execution runtime; omitting it defaults to this Python interpreter."""

    executor: object
    scheduler: object
    runtime_version: Optional[str] = None
