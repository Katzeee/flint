"""Live execution session contract binding a Bridge to its host runtime."""

import _thread
from typing import Callable, Optional

SESSION_STATE_STARTING = "starting"
SESSION_STATE_READY = "ready"
SESSION_STATE_LOST = "lost"
SESSION_STATE_CLOSED = "closed"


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


def _identity(request):
    return request


class ExecutionSession:
    """Live binding through which a Bridge prepares and executes code in a host runtime.

    In-process hosts and Companion hosts without an out-of-process host loop use this
    default implementation backed by an ``executor`` and ``scheduler``. Hosts with an
    independent runtime loop (such as REAPER) subclass it to report ``_mark_lost`` and
    manage host-side resources in ``close()``.
    """

    def __init__(
        self,
        executor: Optional[object] = None,
        scheduler: Optional[object] = None,
        *,
        runtime_version: Optional[str] = None,
        initial_state: str = SESSION_STATE_READY,
    ):
        if initial_state not in (SESSION_STATE_STARTING, SESSION_STATE_READY):
            raise ValueError(f"invalid initial session state: {initial_state!r}")
        self._executor = executor
        self._scheduler = scheduler
        self._runtime_version = runtime_version
        self._state = initial_state
        self._lost_reason: Optional[tuple[str, str]] = None
        self._lost_listeners: list[Callable[[str, str], None]] = []
        self._ready_listeners: list[Callable[[Optional[str]], None]] = []
        # Use `_thread` so constructing a session never imports `threading` off the host main thread.
        self._lock = _thread.allocate_lock()

    @property
    def executor(self):
        return self._executor

    @property
    def scheduler(self):
        return self._scheduler

    @property
    def runtime_version(self) -> Optional[str]:
        with self._lock:
            return self._runtime_version

    @property
    def state(self) -> str:
        with self._lock:
            return self._state

    @property
    def lost_reason(self) -> Optional[tuple[str, str]]:
        with self._lock:
            return self._lost_reason

    def prepare(self, request):
        if self._executor is None:
            return request
        prepare_fn = getattr(self._executor, "prepare", _identity)
        return prepare_fn(request)

    def submit(self, prepared_result, out, err):
        if self._executor is None:
            raise RuntimeError("ExecutionSession has no executor; override submit()")
        return self._executor.run(prepared_result, out, err)

    def on_lost(self, callback: Callable[[str, str], None]) -> Callable[[], None]:
        """Register a listener invoked with ``(code, message)`` when the session becomes lost."""
        immediate = None
        with self._lock:
            if self._state == SESSION_STATE_LOST:
                immediate = self._lost_reason or ("host_session_lost", "host execution session was lost")
            elif self._state != SESSION_STATE_CLOSED:
                self._lost_listeners.append(callback)
        if immediate is not None:
            callback(immediate[0], immediate[1])

        def unregister():
            with self._lock:
                try:
                    self._lost_listeners.remove(callback)
                except ValueError:
                    pass

        return unregister

    def on_ready(self, callback: Callable[[Optional[str]], None]) -> Callable[[], None]:
        """Register a listener invoked with ``runtime_version`` when a starting session becomes ready."""
        with self._lock:
            if self._state == SESSION_STATE_STARTING:
                self._ready_listeners.append(callback)

        def unregister():
            with self._lock:
                try:
                    self._ready_listeners.remove(callback)
                except ValueError:
                    pass

        return unregister

    def _mark_ready(self, runtime_version: Optional[str] = None) -> bool:
        with self._lock:
            if self._state in (SESSION_STATE_LOST, SESSION_STATE_CLOSED):
                return False
            if runtime_version is not None:
                self._runtime_version = runtime_version
            was_starting = self._state == SESSION_STATE_STARTING
            self._state = SESSION_STATE_READY
            listeners = list(self._ready_listeners)
            self._ready_listeners.clear()
            version = self._runtime_version
        if was_starting:
            for listener in listeners:
                listener(version)
        return True

    def _mark_lost(self, code: str, message: str) -> bool:
        with self._lock:
            if self._state in (SESSION_STATE_LOST, SESSION_STATE_CLOSED):
                return False
            self._state = SESSION_STATE_LOST
            self._lost_reason = (code, message)
            listeners = list(self._lost_listeners)
            self._lost_listeners.clear()
            self._ready_listeners.clear()
        for listener in listeners:
            listener(code, message)
        return True

    def close(self) -> None:
        """End the session idempotently and release its scheduler."""
        with self._lock:
            if self._state == SESSION_STATE_CLOSED:
                return
            self._state = SESSION_STATE_CLOSED
            self._lost_listeners.clear()
            self._ready_listeners.clear()
            scheduler = self._scheduler
        if scheduler is not None:
            scheduler.close()
