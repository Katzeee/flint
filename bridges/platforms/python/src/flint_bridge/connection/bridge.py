"""A host's Bridge: its native core and active ExecutionSession."""

import _thread
import platform
import time
from .native_core import NativeCore


def _default_runtime_version():
    return platform.python_implementation() + " " + platform.python_version()


def _settings_payload(address, port, name, token):
    payload = {"address": address, "name": name, "token": token}
    if port is not None:
        payload["port"] = port
    return payload


class Bridge:
    def __init__(
        self,
        session,
        host,
        address,
        port,
        name,
        token="",
        register_shutdown=None,
        on_shutdown=None,
        target=None,
    ):
        self.host = host
        self._session = session
        self._core = None
        self._on_shutdown = on_shutdown
        self._in_shutdown = False
        self._unregister_shutdown = None
        self._stop_lock = _thread.allocate_lock()
        self._stop_listeners = []
        self._stopped_fired = False
        runtime_version = session.runtime_version or _default_runtime_version()
        config = {
            "host": host,
            "settings": _settings_payload(address, port, name, token),
            "runtime_version": runtime_version,
        }
        if session.state in ("starting", "ready"):
            config["initial_session_state"] = session.state
        if target is not None:
            config["target"] = {
                "pid": int(target["pid"]),
                "instance_id": str(target["instance_id"]),
            }
        try:
            if register_shutdown is not None:
                self._unregister_shutdown = register_shutdown(self._handle_shutdown)
            self._core = NativeCore(config, session)
            self._core.set_stop_callback(self._fire_stop_listeners)
        except BaseException:
            self._release_shutdown()
            self._session.close()
            raise

    def _fire_stop_listeners(self):
        with self._stop_lock:
            if self._stopped_fired:
                return
            self._stopped_fired = True
            listeners = list(self._stop_listeners)
            self._stop_listeners.clear()
        for listener in listeners:
            listener()

    def _handle_shutdown(self):
        if self._core is None or self._on_shutdown is None:
            return
        self._in_shutdown = True
        try:
            self._on_shutdown(self)
        finally:
            self._in_shutdown = False

    def _release_shutdown(self):
        unregister = self._unregister_shutdown
        self._unregister_shutdown = None
        if unregister is not None and not self._in_shutdown:
            unregister()

    @property
    def address(self):
        return self.status["settings"]["address"]

    @property
    def port(self):
        return self.status["settings"].get("port")

    @property
    def name(self):
        return self.status["settings"]["name"]

    @property
    def token(self):
        return self.status["settings"]["token"]

    @property
    def instance_id(self):
        return self._core.instance_id

    @property
    def connected(self):
        return self._core.connected

    @property
    def busy(self):
        return self._core.busy

    @property
    def stopped(self):
        return self._core is None or self._core.stopped

    @property
    def session(self):
        return self._session

    def on_stop(self, callback):
        """Invoke `callback` once when the core stops asynchronously (target exit or backend detach)."""
        fire_now = False
        with self._stop_lock:
            if self._stopped_fired:
                fire_now = True
            else:
                self._stop_listeners.append(callback)
        if fire_now:
            callback()

    def on_target_exit(self, callback):
        """Alias for `on_stop`."""
        self.on_stop(callback)

    def on_session_event(self, callback):
        """Invoke `callback` when the active execution session reports state changes."""
        return self._core.on_session_event(callback)

    def replace_session(self, new_session):
        """Replace the active ExecutionSession without recreating the Bridge."""
        self._core.replace_session(new_session)
        self._session = new_session

    @property
    def status(self):
        return self._core.status

    def wait_until_connected(self, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.connected:
                return True
            time.sleep(0.02)
        return self.connected

    def stop(self):
        """Release the Bridge once no started host code remains; False means retry later."""
        if not self._core.stop():
            return False
        self._core.destroy()
        self._release_shutdown()
        self._session.close()
        return True

    def detach(self, reason="detached"):
        """Abandon any in-flight execution, close the session, and destroy the Bridge."""
        if self._core is not None:
            self._core.abandon(reason)
            self._core.stop()
            self._core.destroy()
        self._release_shutdown()
        self._session.close()
        return True

    def _force_reconnect(self):
        self._core.reconnect()

    def check_running(self):
        self._core.check_running()

    def apply_settings(self, address, port, name, token=""):
        self._core.apply_settings(_settings_payload(address, port, name, token))
