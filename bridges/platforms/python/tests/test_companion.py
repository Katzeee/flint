import json
import socket
import sys
import threading
import types

from flint_bridge.companion import CompanionTarget, run_control_loop


class FakeBridge:
    def __init__(self):
        self.stop_callback = None
        self.session_event_callback = None

    def on_target_exit(self, callback):
        self.stop_callback = callback

    def on_session_event(self, callback):
        self.session_event_callback = callback


class FakeManager:
    def __init__(self, target):
        self.target = target
        self.connect_calls = []
        self.configure_calls = []
        self.start_session_calls = 0
        self.restart_session_calls = 0
        self.bridge = FakeBridge()
        self.disconnected = False
        self.detached = False

    def connect(self, **kwargs):
        self.connect_calls.append(kwargs)
        return self.bridge

    def configure(self, **kwargs):
        self.configure_calls.append(kwargs)
        if kwargs.get("name") == "busy":
            raise RuntimeError("Bridge is executing host code")
        return self.bridge

    def start_session(self):
        self.start_session_calls += 1
        return self.bridge

    def restart_session(self):
        self.restart_session_calls += 1
        return self.bridge

    def detach(self):
        self.detached = True
        return True

    def disconnect(self):
        self.disconnected = True
        return True


def _socket_pair():
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    client_sock = socket.create_connection(("127.0.0.1", port))
    server_sock, _ = listener.accept()
    listener.close()
    return client_sock, server_sock


def test_companion_control_loop_handles_start_reconfigure_error_and_shutdown(monkeypatch):
    created = {}

    def create_manager(target):
        mgr = FakeManager(target)
        created["manager"] = mgr
        return mgr

    fake_mod = types.ModuleType("flint_bridge._test_companion_host")
    fake_mod.create_manager = create_manager
    monkeypatch.setitem(sys.modules, fake_mod.__name__, fake_mod)

    client_sock, server_sock = _socket_pair()
    worker = threading.Thread(
        target=run_control_loop, args=(client_sock, "secret-token", fake_mod.__name__), daemon=True
    )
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
            "target": {"pid": 4321, "instance_id": "inst-1", "executable": "C:\\Demo\\app.exe"},
            "context": {"listening_ports": [8080, 8090]},
            "settings": {"address": "127.0.0.1", "port": 26321, "name": "Demo", "token": ""},
        }
    )
    assert resp == {"id": "r1", "ok": True}
    mgr = created["manager"]
    assert mgr.target == CompanionTarget(
        pid=4321,
        instance_id="inst-1",
        executable="C:\\Demo\\app.exe",
        context={"listening_ports": [8080, 8090]},
    )
    assert mgr.connect_calls[0]["target"] == {"pid": 4321, "instance_id": "inst-1"}
    assert mgr.bridge.stop_callback is not None

    resp = rpc(
        {
            "id": "r2",
            "op": "apply_settings",
            "settings": {"address": "127.0.0.1", "port": 26321, "name": "busy", "token": ""},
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
        }
    )
    assert resp == {"id": "r3", "ok": True}
    assert mgr.configure_calls[-1]["name"] == "Renamed"

    resp = rpc({"id": "r4", "op": "shutdown"})
    assert resp == {"id": "r4", "ok": True}
    worker.join(timeout=3.0)
    assert not worker.is_alive()
    assert mgr.disconnected
    reader.close()
    writer.close()
    server_sock.close()


def test_companion_control_loop_exits_on_target_exit_callback(monkeypatch):
    created = {}

    def create_manager(target):
        mgr = FakeManager(target)
        created["manager"] = mgr
        return mgr

    fake_mod = types.ModuleType("flint_bridge._test_companion_exit")
    fake_mod.create_manager = create_manager
    monkeypatch.setitem(sys.modules, fake_mod.__name__, fake_mod)

    client_sock, server_sock = _socket_pair()
    worker = threading.Thread(target=run_control_loop, args=(client_sock, "tok", fake_mod.__name__), daemon=True)
    worker.start()

    reader = server_sock.makefile("r", encoding="utf-8", newline="\n")
    writer = server_sock.makefile("w", encoding="utf-8", newline="\n")
    assert json.loads(reader.readline()) == {"auth": "tok"}

    writer.write(
        json.dumps(
            {
                "id": "s1",
                "op": "start",
                "target": {"pid": 9876, "instance_id": "inst-exit"},
                "context": {},
                "settings": {"address": "127.0.0.1", "port": 26321, "name": "ExitTest", "token": ""},
            }
        )
        + "\n"
    )
    writer.flush()
    assert json.loads(reader.readline()) == {"id": "s1", "ok": True}

    # Firing the BridgeCore target-exit callback immediately tears down the control loop.
    created["manager"].bridge.stop_callback()
    worker.join(timeout=3.0)
    assert not worker.is_alive()
    assert created["manager"].disconnected
    reader.close()
    writer.close()
    server_sock.close()


def test_companion_control_loop_handles_session_events_restart_and_detach(monkeypatch):
    created = {}

    def create_manager(target):
        mgr = FakeManager(target)
        created["manager"] = mgr
        return mgr

    fake_mod = types.ModuleType("flint_bridge._test_companion_session")
    fake_mod.create_manager = create_manager
    monkeypatch.setitem(sys.modules, fake_mod.__name__, fake_mod)

    client_sock, server_sock = _socket_pair()
    worker = threading.Thread(target=run_control_loop, args=(client_sock, "tok", fake_mod.__name__), daemon=True)
    worker.start()

    reader = server_sock.makefile("r", encoding="utf-8", newline="\n")
    writer = server_sock.makefile("w", encoding="utf-8", newline="\n")
    assert json.loads(reader.readline()) == {"auth": "tok"}

    def rpc(payload):
        writer.write(json.dumps(payload) + "\n")
        writer.flush()
        return json.loads(reader.readline())

    assert rpc(
        {
            "id": "s1",
            "op": "start",
            "target": {"pid": 1234, "instance_id": "inst-sess"},
            "context": {},
            "settings": {"address": "127.0.0.1", "port": 26321, "name": "Sess", "token": ""},
        }
    ) == {"id": "s1", "ok": True}

    mgr = created["manager"]
    # Session lost event wakes the control loop without exiting Companion.
    mgr.bridge.session_event_callback({"state": "lost", "code": "reaper_lua_stopped", "message": "exited"})
    assert rpc({"id": "s2", "op": "start_session"}) == {"id": "s2", "ok": True}
    assert mgr.start_session_calls == 1
    assert rpc({"id": "s3", "op": "restart_session"}) == {"id": "s3", "ok": True}
    assert mgr.restart_session_calls == 1
    assert rpc({"id": "s4", "op": "detach"}) == {"id": "s4", "ok": True}

    worker.join(timeout=3.0)
    assert not worker.is_alive()
    assert mgr.detached
    reader.close()
    writer.close()
    server_sock.close()
