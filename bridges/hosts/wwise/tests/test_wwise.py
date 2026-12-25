import socket
import threading

import pytest

from flint_bridge import wwise


def _serve_single_response(payload: bytes) -> tuple[int, threading.Thread]:
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.bind(("127.0.0.1", 0))
    server.listen(1)
    port = server.getsockname()[1]

    def _run():
        try:
            conn, _ = server.accept()
            with conn:
                conn.settimeout(1.0)
                try:
                    conn.recv(1024)
                except OSError:
                    pass
                if payload:
                    conn.sendall(payload)
        finally:
            server.close()

    thread = threading.Thread(target=_run, daemon=True)
    thread.start()
    return port, thread


def test_prioritize_ports_prefers_default_wamp_port_and_deduplicates():
    assert wwise._prioritize_ports([62287, 8090, 8080, 8090]) == [8080, 62287, 8090]
    assert wwise._prioritize_ports([18080, 18081, 18080]) == [18080, 18081]
    assert wwise._prioritize_ports([]) == []


def test_looks_like_waapi_wamp_port_distinguishes_websocket_from_http_and_raw_tcp():
    ws_port, ws_thread = _serve_single_response(
        b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
    )
    http_port, http_thread = _serve_single_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
    raw_port, raw_thread = _serve_single_response(b"")

    try:
        assert wwise._looks_like_waapi_wamp_port(ws_port, timeout=1.0) is True
        assert wwise._looks_like_waapi_wamp_port(http_port, timeout=1.0) is False
        assert wwise._looks_like_waapi_wamp_port(raw_port, timeout=1.0) is False
    finally:
        ws_thread.join(timeout=2.0)
        http_thread.join(timeout=2.0)
        raw_thread.join(timeout=2.0)


def test_probe_wamp_url_skips_non_wamp_and_wrong_pid_and_returns_match():
    prechecked = []
    connected = []

    class FakeClient:
        def __init__(self, url):
            self.url = url
            connected.append(url)

        def __enter__(self):
            return self

        def __exit__(self, exc_type, exc, tb):
            return False

        def call(self, uri):
            assert uri == "ak.wwise.core.getInfo"
            if self.url.endswith(":8080/waapi"):
                return {"processId": 9999}
            if self.url.endswith(":18080/waapi"):
                return {"processId": 4242, "version": {"displayName": "v2025.1.12"}}
            raise RuntimeError("unexpected url")

    def fake_precheck(port):
        prechecked.append(port)
        return port in (8080, 18080)

    url, info = wwise.probe_wamp_url(
        4242,
        [62287, 8090, 8080, 18080],
        client_factory=FakeClient,
        precheck=fake_precheck,
    )
    assert url == "ws://127.0.0.1:18080/waapi"
    assert info["processId"] == 4242
    assert prechecked == [8080, 62287, 8090, 18080]
    assert connected == ["ws://127.0.0.1:8080/waapi", "ws://127.0.0.1:18080/waapi"]


def test_probe_wamp_url_reports_checked_ports_and_disabled_waapi_hint(tmp_path, monkeypatch):
    settings_dir = tmp_path / "Audiokinetic" / "Wwise"
    settings_dir.mkdir(parents=True)
    (settings_dir / "Wwise.wsettings").write_text(
        '<WwiseDocument><PropertyList><Property Name="Waapi\\EnableWaapi" Value="False"/></PropertyList></WwiseDocument>',
        encoding="utf-8",
    )
    monkeypatch.setenv("APPDATA", str(tmp_path))

    with pytest.raises(RuntimeError) as exc_info:
        wwise.probe_wamp_url(4242, [62287, 8090], precheck=lambda _port: False)

    message = str(exc_info.value)
    assert "4242" in message
    assert "[62287, 8090]" in message
    assert "Waapi\\EnableWaapi=False" in message


def test_bind_default_waapi_url_defaults_without_overriding_explicit_url():
    class FakeWaapiClient:
        def __init__(self, url=None, allow_exception=False):
            self.url = url
            self.allow_exception = allow_exception

    wwise.bind_default_waapi_url("ws://127.0.0.1:18080/waapi", client_cls=FakeWaapiClient)

    assert FakeWaapiClient().url == "ws://127.0.0.1:18080/waapi"
    assert FakeWaapiClient(None).url == "ws://127.0.0.1:18080/waapi"
    kw_default = FakeWaapiClient(url=None, allow_exception=True)
    assert kw_default.url == "ws://127.0.0.1:18080/waapi"
    assert kw_default.allow_exception is True

    assert FakeWaapiClient("ws://127.0.0.1:9000/waapi").url == "ws://127.0.0.1:9000/waapi"
    assert FakeWaapiClient(url="ws://127.0.0.1:9000/waapi").url == "ws://127.0.0.1:9000/waapi"

    wwise.bind_default_waapi_url("ws://127.0.0.1:19090/waapi", client_cls=FakeWaapiClient)
    assert FakeWaapiClient().url == "ws://127.0.0.1:19090/waapi"


def test_create_manager_reads_listening_ports_from_companion_target(monkeypatch):
    from flint_bridge import CompanionTarget

    seen = {}

    def fake_probe(target_pid, listening_ports):
        seen["pid"] = target_pid
        seen["ports"] = listening_ports
        return "ws://127.0.0.1:18080/waapi", {"processId": target_pid}

    monkeypatch.setattr(wwise, "probe_wamp_url", fake_probe)
    monkeypatch.setattr(wwise, "bind_default_waapi_url", lambda url: seen.__setitem__("url", url))

    mgr = wwise.create_manager(
        CompanionTarget(
            pid=4242,
            instance_id="wwise-inst",
            executable="C:\\Wwise\\Wwise.exe",
            context={"listening_ports": [8080, 18080]},
        )
    )
    assert mgr.host == "wwise"
    assert seen == {"pid": 4242, "ports": [8080, 18080], "url": "ws://127.0.0.1:18080/waapi"}
