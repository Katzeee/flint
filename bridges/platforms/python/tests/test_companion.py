import json
import socket
import sys
import threading
import types

from flint_bridge.companion import run_control_loop


class FakeBridge:
    def __init__(self):
        self.stopped = False


class FakeManager:
    def __init__(self, target_pid, listening_ports):
        self.target_pid = target_pid
        self.listening_ports = listening_ports
        self.calls = []
        self.bridge = FakeBridge()
        self.disconnected = False

    def attach(self, **kwargs):
        self.calls.append(kwargs)
        if kwargs.get("name") == "busy":
            raise RuntimeError("Bridge is executing host code")
        return "inst-1"

    def current(self):
        return self.bridge

    def disconnect(self):
        self.disconnected = True
        return True


def test_companion_control_loop_handles_start_reconfigure_error_and_shutdown(monkeypatch):
    created = {}

    def create_manager(target_pid, listening_ports):
        mgr = FakeManager(target_pid, listening_ports)
        created["manager"] = mgr
        return mgr

    fake_mod = types.ModuleType("flint_bridge._test_companion_host")
    fake_mod.create_manager = create_manager
    monkeypatch.setitem(sys.modules, fake_mod.__name__, fake_mod)

    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]

    client_sock = socket.create_connection(("127.0.0.1", port))
    server_sock, _ = listener.accept()
    listener.close()

    worker = threading.Thread(target=run_control_loop, args=(client_sock, "secret-token"), daemon=True)
    worker.start()

    reader = server_sock.makefile("r", encoding="utf-8", newline="\n")
    writer = server_sock.makefile("w", encoding="utf-8", newline="\n")

    handshake = json.loads(reader.readline())
    assert handshake == {"auth": "secret-token"}

    def rpc(payload):
        writer.write(json.dumps(payload) + "\n")
        writer.flush()
        return json.loads(reader.readline())

    resp = rpc(
        {
            "id": "r1",
            "op": "start",
            "module": fake_mod.__name__,
            "target_pid": 4321,
            "expected_instance_id": "inst-1",
            "listening_ports": [8080, 8090],
            "settings": {"address": "127.0.0.1", "port": 26321, "name": "Demo", "token": ""},
            "timeout_ms": 5000,
        }
    )
    assert resp == {"id": "r1", "ok": True}
    mgr = created["manager"]
    assert mgr.target_pid == 4321
    assert mgr.listening_ports == [8080, 8090]
    assert mgr.calls[0]["expected_instance_id"] == "inst-1"

    resp = rpc(
        {
            "id": "r2",
            "op": "apply_settings",
            "settings": {"address": "127.0.0.1", "port": 26321, "name": "busy", "token": ""},
            "timeout_ms": 5000,
        }
    )
    assert resp["id"] == "r2"
    assert resp["ok"] is False
    assert "executing host code" in resp["error"]

    resp = rpc(
        {
            "id": "r3",
            "op": "apply_settings",
            "settings": {"address": "127.0.0.1", "port": 26321, "name": "Renamed", "token": ""},
            "timeout_ms": 5000,
        }
    )
    assert resp == {"id": "r3", "ok": True}
    assert mgr.calls[-1]["name"] == "Renamed"

    resp = rpc({"id": "r4", "op": "shutdown"})
    assert resp == {"id": "r4", "ok": True}
    worker.join(timeout=3.0)
    assert not worker.is_alive()
    assert mgr.disconnected
    reader.close()
    writer.close()
    server_sock.close()
