"""C ABI access to the shared host-side Bridge core."""

import ctypes
import hashlib
import json
import os
from pathlib import Path
import pkgutil
import sys
import tempfile

from .errors import BridgeBusyError, BridgeCreationError, BridgeStoppedError
from .execution_binding import bind as bind_execution, ExecutionBinding
from .execution_adapter import ExecutionAdapter

# Creation error codes from the native core.
_CREATION_ERRORS = {1: "invalid_configuration", 2: "claimed", 3: "system"}
_SESSION_STATES = {"starting": 0, "ready": 1, "lost": 3, "closed": 4}
_STOP_CALLBACK = ctypes.CFUNCTYPE(None, ctypes.c_size_t)


def _library_name():
    if sys.platform == "win32":
        return "flint_bridge_core.dll"
    if sys.platform == "darwin":
        return "libflint_bridge_core.dylib"
    return "libflint_bridge_core.so"


def _library_path():
    data = pkgutil.get_data(__package__.rsplit(".", 1)[0], _library_name())
    if data is None:
        raise BridgeCreationError("library_unavailable", "Bridge package has no native connection core")
    digest = hashlib.sha256(data).hexdigest()[:20]
    folder = Path(tempfile.gettempdir()) / "flint-bridge" / digest
    folder.mkdir(parents=True, exist_ok=True)
    target = folder / _library_name()
    if target.exists():
        if target.read_bytes() != data:
            raise BridgeCreationError("library_unavailable", "Extracted Bridge core does not match the package")
    else:
        temporary = folder / (target.name + "." + str(os.getpid()) + ".tmp")
        temporary.write_bytes(data)
        try:
            os.replace(str(temporary), str(target))
        except OSError:
            if not target.exists() or target.read_bytes() != data:
                raise
            if temporary.exists():
                temporary.unlink()
    return target


def _load_bridge_api():
    try:
        bridge_api = ctypes.CDLL(str(_library_path()))
    except OSError as error:
        raise BridgeCreationError("library_unavailable", "Cannot load Bridge core: {}".format(error))
    try:
        _bind(bridge_api)
    except AttributeError as error:
        raise BridgeCreationError("abi_mismatch", "Bridge core is missing {}".format(error))
    if bridge_api.flint_bridge_abi_version() != 3:
        raise BridgeCreationError("abi_mismatch", "Unsupported native Bridge ABI")
    return bridge_api


def _bind(bridge_api):
    bind_execution(bridge_api)
    bridge_api.flint_bridge_abi_version.restype = ctypes.c_uint32
    bridge_api.flint_bridge_create.argtypes = [
        ctypes.c_char_p,
        ctypes.POINTER(ExecutionBinding),
        ctypes.POINTER(ctypes.c_uint32),
        ctypes.POINTER(ctypes.c_void_p),
    ]
    bridge_api.flint_bridge_create.restype = ctypes.c_void_p
    bridge_api.flint_bridge_connected.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_connected.restype = ctypes.c_bool
    bridge_api.flint_bridge_busy.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_busy.restype = ctypes.c_bool
    bridge_api.flint_bridge_stopped.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_stopped.restype = ctypes.c_bool
    bridge_api.flint_bridge_set_stop_callback.argtypes = [ctypes.c_void_p, ctypes.c_size_t, _STOP_CALLBACK]
    bridge_api.flint_bridge_set_stop_callback.restype = ctypes.c_bool
    bridge_api.flint_bridge_instance_id.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_instance_id.restype = ctypes.c_void_p
    bridge_api.flint_bridge_status_json.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_status_json.restype = ctypes.c_void_p
    bridge_api.flint_bridge_reconnect.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_reconnect.restype = ctypes.c_bool
    bridge_api.flint_bridge_apply_settings.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    bridge_api.flint_bridge_apply_settings.restype = ctypes.c_uint32
    bridge_api.flint_bridge_report_session_state.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_char_p,
        ctypes.c_char_p,
        ctypes.c_char_p,
    ]
    bridge_api.flint_bridge_report_session_state.restype = ctypes.c_bool
    bridge_api.flint_bridge_abandon.argtypes = [ctypes.c_void_p, ctypes.c_char_p]
    bridge_api.flint_bridge_abandon.restype = ctypes.c_bool
    bridge_api.flint_bridge_stop.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_stop.restype = ctypes.c_bool
    bridge_api.flint_bridge_destroy.argtypes = [ctypes.c_void_p]
    bridge_api.flint_bridge_resolve_runtime.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_void_p)]
    bridge_api.flint_bridge_resolve_runtime.restype = ctypes.c_void_p
    bridge_api.flint_bridge_string_free.argtypes = [ctypes.c_void_p]


def _encode_optional(value):
    return None if value is None else str(value).encode("utf-8")


class NativeCore:
    def __init__(self, config, session):
        self._bridge_api = _load_bridge_api()
        self._stop_callback = None
        encoded = json.dumps(config, ensure_ascii=False).encode("utf-8")
        self._execution_adapter = ExecutionAdapter(self._bridge_api, session)
        kind = ctypes.c_uint32()
        error = ctypes.c_void_p()
        self._handle = self._bridge_api.flint_bridge_create(
            encoded, ctypes.byref(self._execution_adapter.execution_binding), ctypes.byref(kind), ctypes.byref(error)
        )
        message = self._string(error.value)
        if not self._handle:
            raise BridgeCreationError(
                _CREATION_ERRORS.get(kind.value, "system"), message or "Cannot start native Bridge core"
            )
        self._execution_adapter.attach_core(self)

    def _string(self, pointer):
        if not pointer:
            return None
        try:
            return ctypes.string_at(pointer).decode("utf-8")
        finally:
            self._bridge_api.flint_bridge_string_free(pointer)

    @property
    def connected(self):
        return bool(self._bridge_api.flint_bridge_connected(self._handle))

    @property
    def busy(self):
        return bool(self._bridge_api.flint_bridge_busy(self._handle))

    @property
    def stopped(self):
        if not self._handle:
            return True
        return bool(self._bridge_api.flint_bridge_stopped(self._handle))

    def set_stop_callback(self, callback):
        if callback is None:
            if self._handle:
                self._bridge_api.flint_bridge_set_stop_callback(self._handle, 0, _STOP_CALLBACK())
            self._stop_callback = None
            return
        cb = _STOP_CALLBACK(lambda _ctx: callback())
        self._stop_callback = cb
        if not self._handle or not self._bridge_api.flint_bridge_set_stop_callback(self._handle, 0, cb):
            self._stop_callback = None
            callback()

    def on_session_event(self, callback):
        return self._execution_adapter.on_session_event(callback)

    def replace_session(self, new_session):
        self.check_running()
        self._execution_adapter.replace_session(new_session)

    def report_session_state(self, state, *, code=None, message=None, runtime_version=None):
        if not self._handle:
            return False
        state_code = _SESSION_STATES.get(state)
        if state_code is None:
            raise ValueError(f"invalid host-reported session state: {state!r}")
        return bool(
            self._bridge_api.flint_bridge_report_session_state(
                self._handle,
                state_code,
                _encode_optional(code),
                _encode_optional(message),
                _encode_optional(runtime_version),
            )
        )

    def abandon(self, reason=None):
        if not self._handle:
            return False
        return bool(self._bridge_api.flint_bridge_abandon(self._handle, _encode_optional(reason)))

    @property
    def instance_id(self):
        return self._string(self._bridge_api.flint_bridge_instance_id(self._handle)) or None

    @property
    def status(self):
        return json.loads(self._string(self._bridge_api.flint_bridge_status_json(self._handle)))

    def reconnect(self):
        if not self._bridge_api.flint_bridge_reconnect(self._handle):
            raise BridgeStoppedError()

    def check_running(self):
        if self.stopped:
            raise BridgeStoppedError()

    def apply_settings(self, settings):
        encoded = json.dumps(settings, ensure_ascii=False).encode("utf-8")
        result = self._bridge_api.flint_bridge_apply_settings(self._handle, encoded)
        if result == 1:
            raise BridgeBusyError("Bridge is executing host code")
        if result == 2:
            raise ValueError("Invalid Bridge connection settings")
        if result == 3:
            raise BridgeStoppedError()

    def stop(self):
        """End the connection; False while started host code is still active."""
        if not self._handle:
            return True
        return bool(self._bridge_api.flint_bridge_stop(self._handle))

    def destroy(self):
        self._execution_adapter.detach_session()
        if self._handle:
            self._bridge_api.flint_bridge_destroy(self._handle)
            self._handle = None
        self._stop_callback = None
