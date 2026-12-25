import io
import os
import threading
import time

import pytest

from flint_bridge import CompanionTarget, ExecutionError, ExecutionSession
from flint_bridge import reaper as reaper_host


def test_frame_codec_round_trips_unicode_multiline_and_empty_fields():
    fields = {
        "id": "42",
        "filename": "C:\\temp\\脚本\\probe.lua",
        "code": "local msg = '你好\\n世界'\nprint(msg)\n",
        "empty": "",
        "none": None,
    }
    encoded = reaper_host.encode_frame(fields)
    decoded = reaper_host.decode_frame(encoded)
    assert decoded == {
        "id": "42",
        "filename": "C:\\temp\\脚本\\probe.lua",
        "code": "local msg = '你好\\n世界'\nprint(msg)\n",
        "empty": "",
        "none": "",
    }


def test_parse_stopped_flag_handles_framed_and_legacy_payloads():
    framed = reaper_host.encode_frame({"reason": "heartbeat_timeout", "detail": "stale 15.2s", "timestamp": "1700.0"})
    assert reaper_host.parse_stopped_flag(framed) == {
        "reason": "heartbeat_timeout",
        "detail": "stale 15.2s",
        "timestamp": "1700.0",
    }
    assert reaper_host.parse_stopped_flag(b"stopped\n") == {"reason": "stopped", "detail": "", "timestamp": ""}


def test_build_bootstrap_script_safely_quotes_brackets_and_backslashes():
    script = reaper_host.build_bootstrap_script(
        template="return FLINT_CONFIG\n",
        pipe_name=r"\\.\pipe\flint-reaper-1",
        token="tok]]end",
        session_dir=r"C:\Users\Test\Temp\dir]",
    )
    assert "local FLINT_CONFIG = {" in script
    assert r"\\.\pipe\flint-reaper-1" in script
    assert "tok]]end" in script
    assert r"C:\Users\Test\Temp\dir]" in script
    assert script.endswith("return FLINT_CONFIG\n")


def test_format_runtime_version_includes_reaper_and_lua_versions():
    assert (
        reaper_host.format_runtime_version({"lua_version": "Lua 5.4", "reaper_version": "7.86/x64"})
        == "Lua 5.4 (REAPER 7.86/x64)"
    )
    assert reaper_host.format_runtime_version({"lua_version": "Lua 5.4"}) == "Lua 5.4"
    assert reaper_host.format_runtime_version({}) == "Lua 5.4"


def test_session_submit_round_trips_output_and_structured_errors(tmp_path):
    session_dir = tmp_path / "session"
    session_dir.mkdir()
    session = reaper_host.ReaperExecutionSession(
        target_pid=4242,
        session_dir=session_dir,
        runtime_version="Lua 5.4 (REAPER 7.86/x64)",
        liveness_check=lambda _pid: True,
    )

    stop_worker = threading.Event()
    seen_requests = []

    def fake_reaper_loop():
        req_path = session_dir / "req.ready"
        res_tmp = session_dir / "res.tmp"
        res_path = session_dir / "res.ready"
        stop_path = session_dir / "stop.flag"
        stopped_path = session_dir / "stopped.flag"
        while not stop_worker.is_set():
            if stop_path.is_file():
                stopped_path.write_bytes(reaper_host.encode_frame({"reason": "stop_flag", "detail": ""}))
                return
            if req_path.is_file():
                req = reaper_host.decode_frame(req_path.read_bytes())
                req_path.unlink()
                seen_requests.append(req)
                if req["code"] == "ok":
                    res = {
                        "id": req["id"],
                        "status": "ok",
                        "code": "",
                        "message": "",
                        "traceback": "",
                        "stdout": "tracks=2\n",
                    }
                else:
                    res = {
                        "id": req["id"],
                        "status": "error",
                        "code": "lua_runtime",
                        "message": "attempt to call a nil value",
                        "traceback": "attempt to call a nil value\nstack traceback:\n\tprobe.lua:2: in main chunk",
                        "stdout": "before-crash\n",
                    }
                res_tmp.write_bytes(reaper_host.encode_frame(res))
                os.replace(res_tmp, res_path)
            time.sleep(0.005)

    worker = threading.Thread(target=fake_reaper_loop, daemon=True)
    worker.start()
    try:
        out, err = io.StringIO(), io.StringIO()
        prepared = session.prepare({"code": "ok", "filename": "probe.lua"})
        session.submit(prepared, out, err)
        assert out.getvalue() == "tracks=2\n"
        assert err.getvalue() == ""
        assert seen_requests[0]["filename"] == "probe.lua"

        out2, err2 = io.StringIO(), io.StringIO()
        prepared2 = session.prepare({"code": "boom", "filename": "probe.lua"})
        with pytest.raises(ExecutionError) as exc_info:
            session.submit(prepared2, out2, err2)
        assert out2.getvalue() == "before-crash\n"
        assert exc_info.value.code == "lua_runtime"
        assert exc_info.value.message == "attempt to call a nil value"
        assert "stack traceback:" in exc_info.value.traceback
    finally:
        session.close()
        stop_worker.set()
        worker.join(timeout=2.0)

    assert not session_dir.exists()


def test_session_reports_lost_on_stopped_flag_while_idle_and_during_execution(tmp_path):
    # 1. Idle stopped.flag detection.
    idle_dir = tmp_path / "session-idle"
    idle_dir.mkdir()
    lost_events = []
    lost_signal = threading.Event()
    idle_session = reaper_host.ReaperExecutionSession(
        target_pid=4242,
        session_dir=idle_dir,
        runtime_version="Lua 5.4",
        liveness_check=lambda _pid: True,
        monitor_interval=0.02,
    )
    idle_session.on_lost(lambda code, msg: (lost_events.append((code, msg)), lost_signal.set()))
    try:
        (idle_dir / "stopped.flag").write_bytes(
            reaper_host.encode_frame({"reason": "atexit", "detail": "script exited", "timestamp": "1234"})
        )
        assert lost_signal.wait(2.0)
        assert idle_session.state == "lost"
        assert lost_events[0][0] == "reaper_lua_stopped"
        assert "atexit" in lost_events[0][1]
    finally:
        idle_session.close()

    # 2. Execution-time stopped.flag detection unblocks execute immediately.
    exec_dir = tmp_path / "session-exec"
    exec_dir.mkdir()
    exec_lost = []
    exec_session = reaper_host.ReaperExecutionSession(
        target_pid=4242,
        session_dir=exec_dir,
        runtime_version="Lua 5.4",
        liveness_check=lambda _pid: True,
        monitor_interval=0.02,
    )
    exec_session.on_lost(lambda code, msg: exec_lost.append((code, msg)))

    def drop_flag():
        time.sleep(0.08)
        (exec_dir / "stopped.flag").write_bytes(
            reaper_host.encode_frame({"reason": "poll_error", "detail": "boom", "timestamp": "1235"})
        )

    t = threading.Thread(target=drop_flag, daemon=True)
    t.start()
    try:
        with pytest.raises(ExecutionError) as exc_info:
            exec_session.execute("reaper.CountTracks(0)")
        assert exc_info.value.code == "host_session_lost"
        assert "poll_error" in exc_info.value.message
        assert exec_lost and exec_lost[0][0] == "reaper_lua_stopped"
    finally:
        exec_session.close()
        t.join(timeout=2.0)


def test_session_detects_target_exit_during_execution(tmp_path):
    alive = {"value": True}
    session_dir = tmp_path / "session-exit"
    session_dir.mkdir()
    session = reaper_host.ReaperExecutionSession(
        target_pid=9999,
        session_dir=session_dir,
        runtime_version="Lua 5.4",
        liveness_check=lambda _pid: alive["value"],
    )

    def kill_target():
        time.sleep(0.15)
        alive["value"] = False

    t = threading.Thread(target=kill_target, daemon=True)
    t.start()
    try:
        with pytest.raises(ExecutionError) as exc_info:
            session.execute("reaper.CountTracks(0)")
        assert exc_info.value.code == "host_session_lost"
        assert "9999" in exc_info.value.message
    finally:
        session.close()
        t.join(timeout=2.0)


def test_heartbeat_write_retries_transient_permission_error(tmp_path, monkeypatch):
    session_dir = tmp_path / "session-hb"
    session_dir.mkdir()
    attempts = {"count": 0}
    orig_replace = os.replace

    def flaky_replace(src, dst):
        if str(dst).endswith("heartbeat.txt") and attempts["count"] < 2:
            attempts["count"] += 1
            raise PermissionError("sharing violation")
        return orig_replace(src, dst)

    monkeypatch.setattr(os, "replace", flaky_replace)
    session = reaper_host.ReaperExecutionSession(
        target_pid=4242,
        session_dir=session_dir,
        runtime_version="Lua 5.4",
        liveness_check=lambda _pid: True,
    )
    try:
        assert attempts["count"] == 2
        assert session.heartbeat_consecutive_failures == 0
        assert (session_dir / "heartbeat.txt").is_file()
    finally:
        session.close()


def test_create_manager_rebuilds_session_on_each_call(monkeypatch):
    created = []

    class FakeSession(ExecutionSession):
        def __init__(self, index):
            class DummyScheduler:
                def close(self):
                    pass

            super().__init__(object(), DummyScheduler(), runtime_version=f"Lua 5.4 #{index}")
            self.index = index
            self.closed_flag = False

        def close(self):
            self.closed_flag = True
            super().close()

    def fake_attach(pid):
        s = FakeSession(len(created) + 1)
        created.append((pid, s))
        return s

    monkeypatch.setattr(reaper_host, "_attach_session", fake_attach)

    mgr = reaper_host.create_manager(
        CompanionTarget(pid=7777, instance_id="reaper-inst", executable=r"D:\REAPER\reaper.exe", context={})
    )
    assert mgr.host == "reaper"
    assert created == []
    s1 = mgr.create_session()
    s2 = mgr.create_session()
    assert s1.runtime_version == "Lua 5.4 #1"
    assert s2.runtime_version == "Lua 5.4 #2"
    s1.close()
    s2.close()
    assert s1.closed_flag and s2.closed_flag
