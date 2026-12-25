"""REAPER Companion host adapter: targets a specific REAPER PID and executes native Lua 5.4 on its main thread."""

import ctypes
from ctypes import wintypes
import itertools
import os
from pathlib import Path
import secrets
import shutil
import sys
import tempfile
import threading
import time

from flint_bridge import BridgeManager, ExecutionError, ExecutionSession
from flint_bridge.execution.scheduling import WorkerThread

WM_COPYDATA = 0x004A
REAPER_COPYDATA_RUN = 0x100
SMTO_ABORTIFHUNG = 0x0002

PIPE_ACCESS_INBOUND = 0x00000001
FILE_FLAG_OVERLAPPED = 0x40000000
PIPE_TYPE_BYTE = 0x00000000
PIPE_WAIT = 0x00000000
PIPE_REJECT_REMOTE_CLIENTS = 0x00000008
ERROR_IO_PENDING = 997
ERROR_PIPE_CONNECTED = 535
WAIT_OBJECT_0 = 0
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
STILL_ACTIVE = 259


def encode_frame(fields):
    """Encode a dict of string fields as length-prefixed UTF-8 frames."""
    chunks = []
    for key, value in fields.items():
        data = ("" if value is None else str(value)).encode("utf-8")
        chunks.append(f"{key} {len(data)}\n".encode("ascii") + data + b"\n")
    return b"".join(chunks)


def decode_frame(raw):
    """Decode length-prefixed UTF-8 frames produced by `bootstrap.lua`."""
    fields = {}
    pos = 0
    total = len(raw)
    while pos < total:
        nl = raw.find(b"\n", pos)
        if nl == -1:
            break
        header = raw[pos:nl].decode("ascii", errors="strict")
        key, sep, length_text = header.partition(" ")
        if not sep or not key:
            break
        length = int(length_text)
        start = nl + 1
        end = start + length
        if end > total:
            break
        fields[key] = raw[start:end].decode("utf-8", errors="replace")
        pos = end + 1
    return fields


def parse_stopped_flag(raw):
    """Decode `stopped.flag` metadata produced by `bootstrap.lua` (supports legacy plain text)."""
    fields = decode_frame(raw)
    if fields.get("reason"):
        return {
            "reason": fields.get("reason", "unknown"),
            "detail": fields.get("detail", ""),
            "timestamp": fields.get("timestamp", ""),
        }
    text = raw.decode("utf-8", errors="replace").strip()
    return {"reason": text or "stopped", "detail": "", "timestamp": ""}


def _lua_quote(text):
    """Return a Lua long-bracket literal containing `text` verbatim without escaping pitfalls."""
    eq = ""
    while f"]{eq}]" in text or text.endswith("]" + eq):
        eq += "="
    return f"[{eq}[{text}]{eq}]"


def build_bootstrap_script(template, pipe_name, token, session_dir):
    """Prepend per-session configuration to the bundled `bootstrap.lua` template."""
    header = (
        "local FLINT_CONFIG = {\n"
        f"  pipe = {_lua_quote(pipe_name)},\n"
        f"  token = {_lua_quote(token)},\n"
        f"  dir = {_lua_quote(str(session_dir))},\n"
        "}\n"
    )
    return header + template


def format_runtime_version(handshake):
    """Build a concise host runtime version string from REAPER's handshake payload."""
    lua_ver = (handshake.get("lua_version") or "Lua 5.4").strip()
    reaper_ver = (handshake.get("reaper_version") or "").strip()
    if reaper_ver:
        return f"{lua_ver} (REAPER {reaper_ver})"
    return lua_ver


if sys.platform == "win32":
    _user32 = ctypes.WinDLL("user32", use_last_error=True)
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _INVALID_HANDLE = wintypes.HANDLE(-1).value

    class _COPYDATASTRUCT(ctypes.Structure):
        _fields_ = [
            ("dwData", ctypes.c_size_t),
            ("cbData", wintypes.DWORD),
            ("lpData", ctypes.c_void_p),
        ]

    class _OVERLAPPED(ctypes.Structure):
        _fields_ = [
            ("Internal", ctypes.c_size_t),
            ("InternalHigh", ctypes.c_size_t),
            ("Offset", wintypes.DWORD),
            ("OffsetHigh", wintypes.DWORD),
            ("hEvent", wintypes.HANDLE),
        ]

    _user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    _user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    _user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    _user32.GetClassNameW.restype = ctypes.c_int
    _user32.SendMessageTimeoutW.argtypes = [
        wintypes.HWND,
        wintypes.UINT,
        wintypes.WPARAM,
        wintypes.LPARAM,
        wintypes.UINT,
        wintypes.UINT,
        ctypes.POINTER(ctypes.c_size_t),
    ]
    _user32.SendMessageTimeoutW.restype = ctypes.c_size_t

    _kernel32.CreateNamedPipeW.argtypes = [
        wintypes.LPCWSTR,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.c_void_p,
    ]
    _kernel32.CreateNamedPipeW.restype = wintypes.HANDLE
    _kernel32.CreateEventW.argtypes = [ctypes.c_void_p, wintypes.BOOL, wintypes.BOOL, wintypes.LPCWSTR]
    _kernel32.CreateEventW.restype = wintypes.HANDLE
    _kernel32.ConnectNamedPipe.argtypes = [wintypes.HANDLE, ctypes.POINTER(_OVERLAPPED)]
    _kernel32.ConnectNamedPipe.restype = wintypes.BOOL
    _kernel32.GetOverlappedResult.argtypes = [
        wintypes.HANDLE,
        ctypes.POINTER(_OVERLAPPED),
        ctypes.POINTER(wintypes.DWORD),
        wintypes.BOOL,
    ]
    _kernel32.GetOverlappedResult.restype = wintypes.BOOL
    _kernel32.CancelIoEx.argtypes = [wintypes.HANDLE, ctypes.POINTER(_OVERLAPPED)]
    _kernel32.CancelIoEx.restype = wintypes.BOOL
    _kernel32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    _kernel32.WaitForSingleObject.restype = wintypes.DWORD
    _kernel32.GetNamedPipeClientProcessId.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    _kernel32.GetNamedPipeClientProcessId.restype = wintypes.BOOL
    _kernel32.ReadFile.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
        ctypes.POINTER(_OVERLAPPED),
    ]
    _kernel32.ReadFile.restype = wintypes.BOOL
    _kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _kernel32.OpenProcess.restype = wintypes.HANDLE
    _kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
    _kernel32.GetExitCodeProcess.restype = wintypes.BOOL
    _kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
    _kernel32.CloseHandle.restype = wintypes.BOOL


def find_reaper_hwnds(target_pid):
    """Return all top-level `REAPERwnd` handles owned by `target_pid`."""
    if sys.platform != "win32":
        raise RuntimeError("REAPER attach is currently only supported on Windows")
    found = []
    buf = ctypes.create_unicode_buffer(256)

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def _enum_cb(hwnd, _lparam):
        pid = wintypes.DWORD(0)
        _user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value == target_pid:
            _user32.GetClassNameW(hwnd, buf, 256)
            if buf.value == "REAPERwnd":
                found.append(hwnd)
        return True

    _user32.EnumWindows(_enum_cb, 0)
    return found


def send_reaper_script(hwnd, script_path, timeout_ms=5000):
    """Deliver a `.lua` file path directly to a specific REAPER main window via `WM_COPYDATA` (`0x100`)."""
    payload = str(script_path).encode("utf-8") + b"\x00"
    buf = ctypes.create_string_buffer(payload, len(payload))
    cds = _COPYDATASTRUCT(REAPER_COPYDATA_RUN, len(payload), ctypes.addressof(buf))
    result = ctypes.c_size_t(0)
    ok = _user32.SendMessageTimeoutW(
        hwnd,
        WM_COPYDATA,
        0,
        ctypes.addressof(cds),
        SMTO_ABORTIFHUNG,
        timeout_ms,
        ctypes.byref(result),
    )
    if not ok:
        err = ctypes.get_last_error()
        raise RuntimeError(f"WM_COPYDATA delivery to REAPER window {hwnd:#x} failed (Win32 error {err})")
    if result.value == 0:
        raise RuntimeError(f"REAPER window {hwnd:#x} declined script delivery (result 0)")


def is_process_alive(pid):
    """Return True if the Windows process `pid` is still running."""
    if sys.platform != "win32":
        return True
    handle = _kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return False
    try:
        code = wintypes.DWORD(0)
        if not _kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
            return False
        return code.value == STILL_ACTIVE
    finally:
        _kernel32.CloseHandle(handle)


def _read_overlapped(pipe_handle, event_handle, timeout_sec):
    """Read all bytes from an overlapped inbound named pipe until EOF or timeout."""
    chunks = []
    read_buf = ctypes.create_string_buffer(4096)
    deadline = time.monotonic() + timeout_sec
    while True:
        overlapped = _OVERLAPPED()
        overlapped.hEvent = event_handle
        transferred = wintypes.DWORD(0)
        ok = _kernel32.ReadFile(pipe_handle, read_buf, 4096, ctypes.byref(transferred), ctypes.byref(overlapped))
        if not ok:
            err = ctypes.get_last_error()
            if err == ERROR_IO_PENDING:
                remaining_ms = max(0, int((deadline - time.monotonic()) * 1000))
                wait = _kernel32.WaitForSingleObject(event_handle, remaining_ms)
                if wait != WAIT_OBJECT_0:
                    _kernel32.CancelIoEx(pipe_handle, ctypes.byref(overlapped))
                    raise TimeoutError("Timed out reading REAPER bootstrap handshake")
                if not _kernel32.GetOverlappedResult(
                    pipe_handle, ctypes.byref(overlapped), ctypes.byref(transferred), False
                ):
                    break
            else:
                break
        if transferred.value == 0:
            break
        chunks.append(read_buf.raw[: transferred.value])
    return b"".join(chunks)


def handshake_via_named_pipe(target_pid, pipe_name, expected_token, trigger_fn, timeout_sec=10.0):
    """Create a one-shot local named pipe, invoke `trigger_fn`, and verify the connecting client's OS PID and token."""
    pipe_handle = _kernel32.CreateNamedPipeW(
        pipe_name,
        PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
        PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
        1,
        4096,
        4096,
        int(timeout_sec * 1000),
        None,
    )
    if pipe_handle == _INVALID_HANDLE:
        raise RuntimeError(f"CreateNamedPipeW failed (Win32 error {ctypes.get_last_error()})")

    event_handle = _kernel32.CreateEventW(None, True, False, None)
    if not event_handle:
        _kernel32.CloseHandle(pipe_handle)
        raise RuntimeError(f"CreateEventW failed (Win32 error {ctypes.get_last_error()})")

    try:
        overlapped = _OVERLAPPED()
        overlapped.hEvent = event_handle
        connected = _kernel32.ConnectNamedPipe(pipe_handle, ctypes.byref(overlapped))
        already_connected = False
        if not connected:
            err = ctypes.get_last_error()
            if err == ERROR_PIPE_CONNECTED:
                already_connected = True
            elif err != ERROR_IO_PENDING:
                raise RuntimeError(f"ConnectNamedPipe failed (Win32 error {err})")

        trigger_fn()

        if not connected and not already_connected:
            wait = _kernel32.WaitForSingleObject(event_handle, int(timeout_sec * 1000))
            if wait != WAIT_OBJECT_0:
                _kernel32.CancelIoEx(pipe_handle, ctypes.byref(overlapped))
                raise TimeoutError(
                    f"REAPER PID {target_pid} did not complete bootstrap handshake within {timeout_sec:.1f}s"
                )
            dummy = wintypes.DWORD(0)
            if not _kernel32.GetOverlappedResult(pipe_handle, ctypes.byref(overlapped), ctypes.byref(dummy), False):
                raise RuntimeError(f"Named pipe connect failed (Win32 error {ctypes.get_last_error()})")

        client_pid = wintypes.DWORD(0)
        if not _kernel32.GetNamedPipeClientProcessId(pipe_handle, ctypes.byref(client_pid)):
            raise RuntimeError(f"GetNamedPipeClientProcessId failed (Win32 error {ctypes.get_last_error()})")
        if client_pid.value != target_pid:
            raise RuntimeError(f"REAPER handshake came from unexpected PID {client_pid.value} (expected {target_pid})")

        raw = _read_overlapped(pipe_handle, event_handle, timeout_sec=5.0)
        handshake = decode_frame(raw)
        if handshake.get("token") != expected_token:
            raise RuntimeError("REAPER handshake token mismatch")
        return handshake
    finally:
        _kernel32.CloseHandle(event_handle)
        _kernel32.CloseHandle(pipe_handle)


class ReaperExecutionSession(ExecutionSession):
    """ExecutionSession backed by REAPER's in-host Lua defer loop and file mailbox."""

    def __init__(
        self,
        target_pid,
        session_dir,
        runtime_version,
        liveness_check=is_process_alive,
        scheduler=None,
        heartbeat_interval=1.0,
        monitor_interval=0.1,
    ):
        super().__init__(
            executor=None,
            scheduler=WorkerThread() if scheduler is None else scheduler,
            runtime_version=runtime_version,
        )
        self.target_pid = target_pid
        self.session_dir = Path(session_dir)
        self._liveness_check = liveness_check
        self._heartbeat_interval = heartbeat_interval
        self._monitor_interval = monitor_interval
        self._req_tmp = self.session_dir / "req.tmp"
        self._req_path = self.session_dir / "req.ready"
        self._res_path = self.session_dir / "res.ready"
        self._stop_path = self.session_dir / "stop.flag"
        self._stopped_path = self.session_dir / "stopped.flag"
        self._hb_path = self.session_dir / "heartbeat.txt"
        self._lua_hb_path = self.session_dir / "lua_heartbeat.txt"
        self._seq = itertools.count(1)
        self._closed_event = threading.Event()
        self._lost_event = threading.Event()
        self._hb_consecutive_failures = 0
        self._last_lua_hb_value = None
        self._last_lua_hb_seen = time.monotonic()
        self._write_heartbeat()
        self._monitor_thread = threading.Thread(target=self._monitor_loop, name="flint-reaper-monitor", daemon=True)
        self._monitor_thread.start()

    @property
    def heartbeat_consecutive_failures(self):
        return self._hb_consecutive_failures

    @property
    def last_lua_heartbeat_age(self):
        return time.monotonic() - self._last_lua_hb_seen

    def _write_heartbeat(self):
        tmp = self.session_dir / "heartbeat.tmp"
        payload = f"{time.time():.3f}\n"
        last_error = None
        for attempt in range(5):
            if self._closed_event.is_set():
                return
            try:
                tmp.write_text(payload, encoding="ascii")
                os.replace(tmp, self._hb_path)
                self._hb_consecutive_failures = 0
                return
            except PermissionError as error:
                last_error = error
                time.sleep(0.01 * (attempt + 1))
            except OSError as error:
                last_error = error
                break
        self._hb_consecutive_failures += 1
        if self._hb_consecutive_failures in (3, 10) or self._hb_consecutive_failures % 30 == 0:
            print(
                f"flint-reaper: heartbeat write failed {self._hb_consecutive_failures}x: {last_error}",
                file=sys.stderr,
            )

    def _poll_lua_heartbeat(self):
        try:
            if self._lua_hb_path.is_file():
                value = self._lua_hb_path.read_text(encoding="ascii", errors="replace").strip()
                if value and value != self._last_lua_hb_value:
                    self._last_lua_hb_value = value
                    self._last_lua_hb_seen = time.monotonic()
        except OSError:
            pass

    def _report_lost_from_stopped_flag(self):
        if self._closed_event.is_set() or self._lost_event.is_set():
            return True
        if not self._stopped_path.is_file():
            return False
        try:
            raw = self._stopped_path.read_bytes()
        except OSError:
            raw = b""
        info = parse_stopped_flag(raw)
        reason = info["reason"]
        detail = info["detail"]
        message = f"REAPER Lua session stopped ({reason})" + (f": {detail}" if detail else "")
        self._lost_event.set()
        self._mark_lost("reaper_lua_stopped", message)
        return True

    def _check_liveness(self):
        if self._closed_event.is_set() or self._lost_event.is_set():
            return False
        if self._report_lost_from_stopped_flag():
            return False
        if not self._liveness_check(self.target_pid):
            self._lost_event.set()
            self._mark_lost("host_session_lost", f"REAPER process {self.target_pid} exited")
            return False
        self._poll_lua_heartbeat()
        return True

    def _monitor_loop(self):
        last_hb = time.monotonic()
        while not self._closed_event.wait(self._monitor_interval):
            if not self._check_liveness():
                return
            now = time.monotonic()
            if now - last_hb >= self._heartbeat_interval:
                last_hb = now
                self._write_heartbeat()

    def execute(self, code, filename=None):
        if self._closed_event.is_set():
            raise ExecutionError("REAPER session is closed", code="host_session_lost")
        if not self._check_liveness():
            reason = self.lost_reason
            raise ExecutionError(
                reason[1] if reason else "REAPER session is lost",
                code="host_session_lost",
            )

        req_id = str(next(self._seq))
        try:
            self._res_path.unlink()
        except FileNotFoundError:
            pass

        payload = encode_frame({"id": req_id, "filename": filename or "", "code": code})
        self._req_tmp.write_bytes(payload)
        os.replace(self._req_tmp, self._req_path)

        last_alive_check = time.monotonic()
        while True:
            if self._closed_event.is_set():
                raise ExecutionError("REAPER session closed during execution", code="host_session_lost")
            if self._lost_event.is_set() or self._report_lost_from_stopped_flag():
                reason = self.lost_reason
                raise ExecutionError(
                    reason[1] if reason else "REAPER Lua session stopped during execution",
                    code="host_session_lost",
                )
            if self._res_path.is_file():
                try:
                    raw = self._res_path.read_bytes()
                    self._res_path.unlink()
                except OSError:
                    time.sleep(0.005)
                    continue
                res = decode_frame(raw)
                if res.get("id") != req_id:
                    continue
                return res
            now = time.monotonic()
            if now - last_alive_check >= 0.25:
                last_alive_check = now
                if not self._liveness_check(self.target_pid):
                    self._lost_event.set()
                    message = f"REAPER process {self.target_pid} exited during execution"
                    self._mark_lost("host_session_lost", message)
                    raise ExecutionError(message, code="host_session_lost")
            time.sleep(0.005)

    def submit(self, prepared_result, out, err):
        res = self.execute(prepared_result["code"], prepared_result.get("filename"))
        stdout = res.get("stdout") or ""
        if stdout:
            out.write(stdout)
        if res.get("status") != "ok":
            raise ExecutionError(
                res.get("message") or "REAPER Lua execution failed",
                traceback=res.get("traceback") or "",
                code=res.get("code") or "lua_runtime",
            )

    def close(self):
        if self._closed_event.is_set():
            super().close()
            return
        self._closed_event.set()
        try:
            self._stop_path.write_text("stop\n", encoding="ascii")
        except OSError:
            pass
        if self._liveness_check(self.target_pid) and not self._lost_event.is_set():
            deadline = time.monotonic() + 0.35
            while time.monotonic() < deadline and not self._stopped_path.is_file():
                time.sleep(0.01)
        if self._monitor_thread.is_alive() and threading.current_thread() is not self._monitor_thread:
            self._monitor_thread.join(timeout=0.5)
        shutil.rmtree(self.session_dir, ignore_errors=True)
        super().close()


def _attach_session(target_pid):
    hwnds = find_reaper_hwnds(target_pid)
    if not hwnds:
        raise RuntimeError(
            f"Could not find a REAPER main window (REAPERwnd) for PID {target_pid}. "
            "Ensure REAPER has finished starting."
        )
    hwnd = hwnds[0]
    template = Path(__file__).with_name("bootstrap.lua").read_text(encoding="utf-8")
    session_dir = Path(tempfile.mkdtemp(prefix=f"flint-reaper-{target_pid}-"))
    token = secrets.token_hex(16)
    pipe_name = f"\\\\.\\pipe\\flint-reaper-{target_pid}-{token[:16]}"
    script_path = session_dir / "bootstrap.lua"
    try:
        (session_dir / "heartbeat.txt").write_text(f"{time.time():.3f}\n", encoding="ascii")
        script_path.write_text(build_bootstrap_script(template, pipe_name, token, session_dir), encoding="utf-8")
        handshake = handshake_via_named_pipe(
            target_pid=target_pid,
            pipe_name=pipe_name,
            expected_token=token,
            trigger_fn=lambda: send_reaper_script(hwnd, script_path),
        )
        try:
            script_path.unlink()
        except OSError:
            pass
        return ReaperExecutionSession(target_pid, session_dir, format_runtime_version(handshake))
    except BaseException:
        shutil.rmtree(session_dir, ignore_errors=True)
        raise


def create_manager(target):
    return BridgeManager(
        "reaper",
        create_session=lambda: _attach_session(target.pid),
        dispatch_initialization=lambda callback: callback(),
    )
