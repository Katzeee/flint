"""Generic Companion Bridge process entrypoint and isolated loopback control loop."""

from dataclasses import dataclass, field
from typing import Mapping, Optional


@dataclass(frozen=True)
class CompanionTarget:
    """Target host process metadata supplied to a Companion host adapter."""

    pid: int
    instance_id: str
    executable: Optional[str] = None
    context: Mapping[str, object] = field(default_factory=dict)


def _send(sock, payload):
    import json

    sock.sendall((json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8"))


def run_control_loop(control_sock, auth_token, host_module):
    from importlib import import_module
    import json
    from queue import Empty, Queue
    import select
    import socket
    import threading
    import time

    wake_r, wake_w = socket.socketpair()
    wake_r.setblocking(False)
    stop_event = threading.Event()
    session_events = Queue()

    def _signal_wake():
        try:
            wake_w.sendall(b"\x01")
        except OSError:
            pass

    def _wake_stop():
        if stop_event.is_set():
            return
        stop_event.set()
        _signal_wake()

    def _wake_session_event(event):
        session_events.put(event)
        _signal_wake()

    def _drain_wake():
        while True:
            try:
                if not wake_r.recv(1024):
                    break
            except BlockingIOError:
                break
            except OSError:
                break
        while True:
            try:
                session_events.get_nowait()
            except Empty:
                break

    _send(control_sock, {"auth": auth_token})

    manager = None
    detached = False
    buffer = bytearray()
    try:
        running = True
        while running and not stop_event.is_set():
            while b"\n" not in buffer:
                if stop_event.is_set():
                    running = False
                    break
                readable, _, _ = select.select([control_sock, wake_r], [], [])
                if wake_r in readable:
                    _drain_wake()
                    if stop_event.is_set():
                        running = False
                        break
                if control_sock in readable:
                    chunk = control_sock.recv(4096)
                    if not chunk:
                        running = False
                        break
                    buffer.extend(chunk)
            if not running:
                break

            while b"\n" in buffer and not stop_event.is_set():
                newline = buffer.index(b"\n")
                raw = bytes(buffer[:newline])
                del buffer[: newline + 1]
                line = raw.decode("utf-8").strip()
                if not line:
                    continue
                req_id = ""
                op = ""
                try:
                    request = json.loads(line)
                    req_id = request["id"]
                    op = request["op"]
                    if op == "start":
                        if manager is not None:
                            raise RuntimeError("companion already started")
                        raw_target = request["target"]
                        target = CompanionTarget(
                            pid=int(raw_target["pid"]),
                            instance_id=str(raw_target["instance_id"]),
                            executable=raw_target.get("executable"),
                            context=dict(request.get("context") or {}),
                        )
                        mod = import_module(host_module)
                        factory = getattr(mod, "create_manager", None)
                        if factory is None:
                            raise RuntimeError(f"host module {host_module!r} has no create_manager()")
                        manager = factory(target)
                        bridge = manager.connect(
                            **request["settings"],
                            target={"pid": target.pid, "instance_id": target.instance_id},
                        )
                        # Wake the control loop immediately on target exit or execution session state events.
                        bridge.on_target_exit(_wake_stop)
                        if hasattr(bridge, "on_session_event"):
                            bridge.on_session_event(_wake_session_event)
                        _send(control_sock, {"id": req_id, "ok": True})
                    elif op == "start_session":
                        if manager is None:
                            raise RuntimeError("companion has not been started")
                        manager.start_session()
                        _send(control_sock, {"id": req_id, "ok": True})
                    elif op == "restart_session":
                        if manager is None:
                            raise RuntimeError("companion has not been started")
                        manager.restart_session()
                        _send(control_sock, {"id": req_id, "ok": True})
                    elif op == "apply_settings":
                        if manager is None:
                            raise RuntimeError("companion has not been started")
                        manager.configure(**request["settings"])
                        _send(control_sock, {"id": req_id, "ok": True})
                    elif op == "detach":
                        if manager is not None:
                            manager.detach()
                            detached = True
                        _send(control_sock, {"id": req_id, "ok": True})
                        running = False
                        break
                    elif op == "shutdown":
                        _send(control_sock, {"id": req_id, "ok": True})
                        running = False
                        break
                    else:
                        raise ValueError(f"unknown companion op {op!r}")
                except BaseException as error:
                    _send(control_sock, {"id": req_id, "ok": False, "error": str(error) or type(error).__name__})
                    if op == "start":
                        running = False
                        break
    except OSError:
        # Control socket closed by supervisor.
        pass
    finally:
        stop_event.set()
        if manager is not None and not detached:
            deadline = time.monotonic() + 2.0
            closed = False
            while time.monotonic() < deadline:
                if manager.disconnect():
                    closed = True
                    break
                time.sleep(0.02)
            if not closed and hasattr(manager, "detach"):
                manager.detach()
        for sock in (wake_r, wake_w, control_sock):
            try:
                sock.close()
            except OSError:
                pass


def main(host_module):
    import os
    import socket

    port = int(os.environ.pop("FLINT_COMPANION_PORT"))
    token = os.environ.pop("FLINT_COMPANION_TOKEN")
    sock = socket.create_connection(("127.0.0.1", port), timeout=10.0)
    sock.settimeout(None)
    run_control_loop(sock, token, host_module)
