"""A host's Bridge: its native core and the scheduler it runs callbacks on."""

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
        capabilities,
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
        self._scheduler = capabilities.scheduler
        self._core = None
        self._on_shutdown = on_shutdown
        self._in_shutdown = False
        self._unregister_shutdown = None
        runtime_version = capabilities.runtime_version or _default_runtime_version()
        config = {
            "host": host,
            "settings": _settings_payload(address, port, name, token),
            "runtime_version": runtime_version,
        }
        if target is not None:
            config["target"] = {
                "pid": int(target["pid"]),
                "instance_id": str(target["instance_id"]),
            }
        try:
            if register_shutdown is not None:
                self._unregister_shutdown = register_shutdown(self._handle_shutdown)
            self._core = NativeCore(config, capabilities)
        except BaseException:
            self._release_shutdown()
            self._scheduler.close()
            raise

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

    def on_target_exit(self, callback):
        """Invoke `callback` once if the core stops asynchronously (e.g. watched target exits)."""
        self._core.set_stop_callback(callback)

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
        self._scheduler.close()
        return True

    def _force_reconnect(self):
        self._core.reconnect()

    def check_running(self):
        self._core.check_running()

    def apply_settings(self, address, port, name, token=""):
        self._core.apply_settings(_settings_payload(address, port, name, token))
