"""Generic Companion Bridge process entrypoint and isolated loopback control loop."""

from importlib import import_module
import json
import os
import socket
import threading
import time


def _send(writer, payload):
    writer.write(json.dumps(payload, ensure_ascii=False) + "\n")
    writer.flush()


def _watch_target_exit(manager, stop_event, control_sock):
    while not stop_event.is_set():
        bridge = manager.current()
        if bridge is not None and bridge.stopped:
            try:
                manager.disconnect()
            except Exception:
                pass
            try:
                control_sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                control_sock.close()
            except OSError:
                pass
            return
        stop_event.wait(0.05)


def run_control_loop(control_sock, auth_token):
    reader = control_sock.makefile("r", encoding="utf-8", newline="\n")
    writer = control_sock.makefile("w", encoding="utf-8", newline="\n")
    _send(writer, {"auth": auth_token})

    manager = None
    stop_watch = threading.Event()
    watcher = None
    try:
        for raw in reader:
            line = raw.strip()
            if not line:
                continue
            request = json.loads(line)
            req_id = request["id"]
            op = request["op"]
            try:
                if op == "start":
                    if manager is not None:
                        raise RuntimeError("companion already started")
                    host_module = import_module(request["module"])
                    factory = getattr(host_module, "create_manager", None)
                    if factory is None:
                        raise RuntimeError(f"host module {request['module']!r} has no create_manager()")
                    manager = factory(
                        target_pid=request["target_pid"],
                        listening_ports=request.get("listening_ports", []),
                    )
                    timeout = max(1.0, request.get("timeout_ms", 20000) / 1000.0)
                    manager.attach(
                        **request["settings"],
                        timeout=timeout,
                        target_pid=request["target_pid"],
                        expected_instance_id=request["expected_instance_id"],
                    )
                    watcher = threading.Thread(
                        target=_watch_target_exit,
                        args=(manager, stop_watch, control_sock),
                        daemon=True,
                    )
                    watcher.start()
                    _send(writer, {"id": req_id, "ok": True})
                elif op == "apply_settings":
                    if manager is None:
                        raise RuntimeError("companion has not been started")
                    timeout = max(1.0, request.get("timeout_ms", 20000) / 1000.0)
                    manager.attach(**request["settings"], timeout=timeout)
                    _send(writer, {"id": req_id, "ok": True})
                elif op == "shutdown":
                    _send(writer, {"id": req_id, "ok": True})
                    break
                else:
                    raise ValueError(f"unknown companion op {op!r}")
            except BaseException as error:
                _send(writer, {"id": req_id, "ok": False, "error": str(error) or type(error).__name__})
                if op == "start":
                    break
    except OSError:
        # Control socket closed by supervisor or target-exit watcher.
        pass
    finally:
        stop_watch.set()
        if manager is not None:
            deadline = time.monotonic() + 2.0
            while not manager.disconnect() and time.monotonic() < deadline:
                time.sleep(0.02)
        for stream in (writer, reader, control_sock):
            try:
                stream.close()
            except OSError:
                pass


def main():
    port = int(os.environ.pop("FLINT_COMPANION_PORT"))
    token = os.environ.pop("FLINT_COMPANION_TOKEN")
    sock = socket.create_connection(("127.0.0.1", port), timeout=10.0)
    sock.settimeout(None)
    run_control_loop(sock, token)
