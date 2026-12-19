"""Wwise Companion host adapter: binds official `waapi.WaapiClient` to the attached Wwise PID."""

import os
from pathlib import Path
import socket
import xml.etree.ElementTree as ET

from flint_bridge import BridgeManager
from flint_bridge.execution.capabilities import ExecutionCapabilities
from flint_bridge.execution.executor import CodeExecutor
from flint_bridge.execution.scheduling import WorkerThread

DEFAULT_WAMP_PORT = 8080
WAAPI_URL = None
WWISE_PID = None


def _prioritize_ports(listening_ports):
    ports = [int(port) for port in listening_ports]
    unique = []
    seen = set()
    if DEFAULT_WAMP_PORT in ports:
        unique.append(DEFAULT_WAMP_PORT)
        seen.add(DEFAULT_WAMP_PORT)
    for port in ports:
        if port not in seen:
            unique.append(port)
            seen.add(port)
    return unique


def _looks_like_waapi_wamp_port(port, timeout=1.0):
    """Fast WebSocket handshake pre-check so non-HTTP listeners (e.g. SoundEngine ports) fail quickly."""
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
            sock.settimeout(timeout)
            request = (
                f"GET /waapi HTTP/1.1\r\n"
                f"Host: 127.0.0.1:{port}\r\n"
                f"Upgrade: websocket\r\n"
                f"Connection: Upgrade\r\n"
                f"Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
                f"Sec-WebSocket-Version: 13\r\n"
                f"Sec-WebSocket-Protocol: wamp.2.json\r\n\r\n"
            ).encode("ascii")
            sock.sendall(request)
            header = sock.recv(512)
            return b"101 " in header and b"websocket" in header.lower()
    except OSError:
        return False


def _waapi_disabled_hint():
    appdata = os.environ.get("APPDATA")
    if not appdata:
        return ""
    settings_path = Path(appdata) / "Audiokinetic" / "Wwise" / "Wwise.wsettings"
    if not settings_path.is_file():
        return ""
    try:
        root = ET.parse(settings_path).getroot()
        for prop in root.iter("Property"):
            if prop.attrib.get("Name") == "Waapi\\EnableWaapi" and prop.attrib.get("Value", "").lower() == "false":
                return " (User Preferences currently has Waapi\\EnableWaapi=False)"
    except Exception:
        pass
    return ""


def probe_wamp_url(target_pid, listening_ports, client_factory=None, precheck=None):
    """Find the WAAPI WAMP endpoint owned by `target_pid` via `ak.wwise.core.getInfo`."""
    if precheck is None:
        precheck = _looks_like_waapi_wamp_port

    ports = _prioritize_ports(listening_ports)
    for port in ports:
        if not precheck(port):
            continue
        if client_factory is None:
            from waapi import WaapiClient

            client_factory = WaapiClient
        url = f"ws://127.0.0.1:{port}/waapi"
        try:
            with client_factory(url) as client:
                info = client.call("ak.wwise.core.getInfo")
        except Exception:
            continue
        if isinstance(info, dict) and info.get("processId") == target_pid:
            return url, info

    hint = _waapi_disabled_hint()
    raise RuntimeError(
        f"Could not locate a WAAPI WAMP server for Wwise PID {target_pid} "
        f"(checked ports: {ports}). Verify Project > User Preferences > "
        f"Enable Wwise Authoring API is enabled and no port conflict occurred{hint}."
    )


def bind_default_waapi_url(url, client_cls=None):
    """Set `WaapiClient`'s default `url` to the attached Wwise instance while honoring explicit URLs."""
    if client_cls is None:
        from waapi import WaapiClient

        client_cls = WaapiClient
    orig_init = getattr(client_cls, "_flint_orig_init", None)
    if orig_init is None:
        orig_init = client_cls.__init__
        client_cls._flint_orig_init = orig_init

    def _bound_init(self, *args, **kwargs):
        if args:
            if args[0] is None:
                args = (url,) + args[1:]
        elif kwargs.get("url") is None:
            kwargs["url"] = url
        return orig_init(self, *args, **kwargs)

    client_cls.__init__ = _bound_init


def create_manager(target_pid, listening_ports):
    global WAAPI_URL, WWISE_PID
    url, _info = probe_wamp_url(target_pid, listening_ports)
    bind_default_waapi_url(url)
    WAAPI_URL = url
    WWISE_PID = target_pid

    def create_execution():
        return ExecutionCapabilities(CodeExecutor(), WorkerThread())

    def dispatch_initialization(callback):
        callback()

    return BridgeManager("wwise", create_execution, dispatch_initialization)
