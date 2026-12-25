"""Manage a host's Bridge and its ExecutionSession lifecycle."""

import _thread
from dataclasses import dataclass
import sys
import time
from typing import Callable, Optional

from ..execution.session import ExecutionSession

_SERVICE = "_flint_bridge_service"
_LOCK = "_flint_bridge_lifecycle_lock"

# Loaded lazily on first Bridge creation so importing a host module during
# attach does not import `threading` before the host's main thread runs.
Bridge = None


def _bridge_class():
    global Bridge
    if Bridge is None:
        from .bridge import Bridge as bridge_cls

        Bridge = bridge_cls
    return Bridge


def _lifecycle_lock():
    import threading

    return sys.__dict__.setdefault(_LOCK, threading.RLock())


class _PendingAttempt:
    """Thread-safe one-shot latch using `_thread` so waiting avoids importing `threading`."""

    def __init__(self):
        self._guard = _thread.allocate_lock()
        self._done = _thread.allocate_lock()
        self._done.acquire()
        self._state = "pending"
        self._result = None
        self._error = None

    def start(self):
        with self._guard:
            if self._state != "pending":
                return False
            self._state = "running"
            return True

    def set_result(self, value):
        with self._guard:
            self._result = value
            self._state = "finished"
        self._done.release()

    def set_exception(self, error):
        with self._guard:
            self._error = error
            self._state = "finished"
        self._done.release()

    def cancel(self):
        with self._guard:
            if self._state != "pending":
                return False
            self._state = "cancelled"
            return True

    def done(self):
        with self._guard:
            return self._state == "finished"

    def wait(self, timeout):
        if not self._done.acquire(True, max(0.0, timeout)):
            return False
        self._done.release()
        return True

    def outcome(self):
        if self._error is not None:
            raise self._error
        return self._result


@dataclass(frozen=True)
class BridgeManager:
    """Manage a fixed host's Bridge and ExecutionSession; construction does not start a connection."""

    host: str
    create_session: Callable[[], ExecutionSession]
    dispatch_initialization: Callable[[Callable[[], None]], None]
    register_shutdown: Optional[Callable[[Callable[[], None]], Callable[[], None]]] = None

    @classmethod
    def standard(
        cls,
        host: str,
        create_scheduler: Optional[Callable[[], object]] = None,
        dispatch_initialization: Optional[Callable[[Callable[[], None]], None]] = None,
        register_shutdown: Optional[Callable[[Callable[[], None]], Callable[[], None]]] = None,
        create_executor: Optional[Callable[[], object]] = None,
        runtime_version: Optional[str] = None,
    ):
        """Build a BridgeManager backed by a default ExecutionSession."""
        dispatcher = (lambda callback: callback()) if dispatch_initialization is None else dispatch_initialization

        def create_session():
            from ..execution.executor import CodeExecutor
            from ..execution.scheduling import WorkerThread

            executor = CodeExecutor() if create_executor is None else create_executor()
            scheduler = WorkerThread() if create_scheduler is None else create_scheduler()
            return ExecutionSession(executor, scheduler, runtime_version=runtime_version)

        return cls(host, create_session, dispatcher, register_shutdown)

    def connect(
        self,
        address="127.0.0.1",
        port=None,
        name=None,
        token="",
        target=None,
    ):
        """Reuse a matching Bridge or create one with a fresh ExecutionSession.

        None selects this machine's Bridge port; an empty token presents this
        machine's Bridge token.
        """
        with _lifecycle_lock():
            current = getattr(sys, _SERVICE, None)
            if current is not None:
                current.check_running()
                if (current.host, current.address, current.port, current.token) != (self.host, address, port, token):
                    raise RuntimeError("Disconnect the existing bridge before changing its endpoint, token, or host")
                return current
            session = self.create_session()
            bridge = _bridge_class()(
                session,
                self.host,
                address,
                port,
                self.host if name is None else name,
                token,
                register_shutdown=self.register_shutdown,
                on_shutdown=self._disconnect_instance,
                target=target,
            )
            if target is None and hasattr(bridge, "on_stop"):
                bridge.on_stop(lambda: self._detach_instance(bridge))
            setattr(sys, _SERVICE, bridge)
            return bridge

    def configure(
        self,
        address="127.0.0.1",
        port=None,
        name=None,
        token="",
    ):
        """Apply settings without replacing the existing Bridge."""
        with _lifecycle_lock():
            current = getattr(sys, _SERVICE, None)
            if current is None:
                return self.connect(address, port, name, token)
            if current.host != self.host:
                raise RuntimeError("Disconnect the existing host Bridge before changing host type")
            current.apply_settings(address, port, current.name if name is None else name, token)
            return current

    def start_session(self):
        """Ensure the current Bridge has an active session, restarting if lost or closed."""
        with _lifecycle_lock():
            bridge = self.current()
            if bridge is None:
                raise RuntimeError("No Bridge has been started for this host")
            bridge.check_running()
            state = bridge.status.get("session", {}).get("state")
            if state in ("lost", "closed"):
                return self.restart_session()
            return bridge

    def restart_session(self):
        """Replace the current Bridge's ExecutionSession with a fresh one."""
        with _lifecycle_lock():
            bridge = self.current()
            if bridge is None:
                raise RuntimeError("No Bridge has been started for this host")
            bridge.check_running()
            new_session = self.create_session()
            try:
                bridge.replace_session(new_session)
            except BaseException:
                new_session.close()
                raise
            return bridge

    def attach(
        self,
        address="127.0.0.1",
        port=None,
        name=None,
        token="",
        timeout=20,
        target=None,
    ):
        """Schedule connection on the host thread and wait for registration.

        Call from a worker thread when the host scheduler queues work onto its
        main thread. Errors propagate to the caller of attach.
        """
        deadline = time.monotonic() + timeout
        attempt = _PendingAttempt()

        def establish():
            if not attempt.start():
                return
            try:
                # Bind Python's `threading._main_thread` on the host's execution thread
                # before any Bridge component imports `threading`.
                import threading  # noqa: F401

                if target is not None:
                    current = getattr(sys, _SERVICE, None)
                    if current is None:
                        bridge = self.connect(address, port, name, token, target=target)
                    else:
                        if current.instance_id != target["instance_id"]:
                            raise RuntimeError("Existing Bridge targets a different process instance")
                        bridge = self.configure(address, port, name, token)
                else:
                    bridge = self.configure(address, port, name, token)
            except BaseException as error:
                attempt.set_exception(error)
            else:
                attempt.set_result(bridge)

        try:
            self.dispatch_initialization(establish)
        except BaseException:
            attempt.cancel()
            raise
        if attempt.wait(max(0.0, deadline - time.monotonic())) or attempt.done():
            bridge = attempt.outcome()
        elif attempt.cancel():
            raise TimeoutError("Bridge initialization timed out and was cancelled before starting") from None
        else:
            raise TimeoutError("Bridge initialization is still in progress; connection outcome is unknown") from None
        if not bridge.wait_until_connected(max(0.0, deadline - time.monotonic())):
            obstacle = bridge.status["connection"].get("obstacle")
            raise RuntimeError(
                "Bridge registration did not complete" + (": " + obstacle["message"] if obstacle else "")
            )
        return bridge.instance_id

    def current(self):
        """Return this host's Bridge in the current interpreter, if present."""
        bridge = getattr(sys, _SERVICE, None)
        return bridge if bridge is not None and bridge.host == self.host else None

    def reconnect(self):
        with _lifecycle_lock():
            bridge = self.current()
            if bridge is None:
                raise RuntimeError("No Bridge has been started for this host")
            bridge._force_reconnect()
            return bridge

    def disconnect(self):
        """Release this host's Bridge; running code must finish before disposal."""
        with _lifecycle_lock():
            bridge = self.current()
            if bridge is None:
                return True
            return self._disconnect_instance(bridge)

    def detach(self, reason="detached"):
        """Abandon any in-flight execution, close the session, and release the Bridge."""
        with _lifecycle_lock():
            bridge = self.current()
            if bridge is None:
                return True
            return self._detach_instance(bridge, reason=reason)

    def _disconnect_instance(self, bridge):
        with _lifecycle_lock():
            if getattr(sys, _SERVICE, None) is not bridge:
                return True
            if not bridge.stop():
                return False
            delattr(sys, _SERVICE)
            return True

    def _detach_instance(self, bridge, reason="detached"):
        with _lifecycle_lock():
            if getattr(sys, _SERVICE, None) is not bridge:
                return True
            bridge.detach(reason=reason)
            delattr(sys, _SERVICE)
            return True
