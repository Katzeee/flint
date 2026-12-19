"""Generic Companion Bridge process entrypoint and isolated loopback control loop."""

from importlib import import_module
import json
import os
import select
import socket
import threading
import time


def _send(sock, payload):
    sock.sendall((json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8"))


def run_control_loop(control_sock, auth_token):
    wake_r, wake_w = socket.socketpair()
    stop_event = threading.Event()

    def _wake_stop():
        if stop_event.is_set():
            return
        stop_event.set()
        try:
            wake_w.sendall(b"\x01")
        except OSError:
            pass

    _send(control_sock, {"auth": auth_token})

    manager = None
    buffer = bytearray()
    try:
        running = True
        while running and not stop_event.is_set():
            while b"\n" not in buffer:
                if stop_event.is_set():
                    running = False
                    break
                readable, _, _ = select.select([control_sock, wake_r], [], [])
                if wake_r in readable or stop_event.is_set():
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
                        target = request["target"]
                        host_module = import_module(request["module"])
                        factory = getattr(host_module, "create_manager", None)
                        if factory is None:
                            raise RuntimeError(f"host module {request['module']!r} has no create_manager()")
                        manager = factory(
                            target_pid=target["pid"],
                            listening_ports=request.get("listening_ports", []),
                        )
                        bridge = manager.connect(**request["settings"], target=target)
                        # Wake the control loop immediately when BridgeCore's target watcher detects target exit.
                        bridge.on_target_exit(_wake_stop)
                        _send(control_sock, {"id": req_id, "ok": True})
                    elif op == "apply_settings":
                        if manager is None:
                            raise RuntimeError("companion has not been started")
                        manager.configure(**request["settings"])
                        _send(control_sock, {"id": req_id, "ok": True})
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
        if manager is not None:
            deadline = time.monotonic() + 2.0
            while not manager.disconnect() and time.monotonic() < deadline:
                time.sleep(0.02)
        for sock in (wake_r, wake_w, control_sock):
            try:
                sock.close()
            except OSError:
                pass


def main():
    port = int(os.environ.pop("FLINT_COMPANION_PORT"))
    token = os.environ.pop("FLINT_COMPANION_TOKEN")
    sock = socket.create_connection(("127.0.0.1", port), timeout=10.0)
    sock.settimeout(None)
    run_control_loop(sock, token)
