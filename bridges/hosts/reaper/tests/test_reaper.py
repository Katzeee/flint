import io
import os
import threading
import time

import pytest

from flint_bridge import CompanionTarget, ExecutionError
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


def test_session_and_executor_round_trip_output_and_structured_errors(tmp_path):
    session_dir = tmp_path / "session"
    session_dir.mkdir()
    session = reaper_host.ReaperSession(
        target_pid=4242,
        session_dir=session_dir,
        runtime_version="Lua 5.4 (REAPER 7.86/x64)",
        liveness_check=lambda _pid: True,
    )
    executor = reaper_host.ReaperExecutor(session)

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
                stopped_path.write_text("stopped\n", encoding="ascii")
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
        prepared = executor.prepare({"code": "ok", "filename": "probe.lua"})
        executor.run(prepared, out, err)
        assert out.getvalue() == "tracks=2\n"
        assert err.getvalue() == ""
        assert seen_requests[0]["filename"] == "probe.lua"

        out2, err2 = io.StringIO(), io.StringIO()
        prepared2 = executor.prepare({"code": "boom", "filename": "probe.lua"})
        with pytest.raises(ExecutionError) as exc_info:
            executor.run(prepared2, out2, err2)
        assert out2.getvalue() == "before-crash\n"
        assert exc_info.value.code == "lua_runtime"
        assert exc_info.value.message == "attempt to call a nil value"
        assert "stack traceback:" in exc_info.value.traceback
    finally:
        session.close()
        stop_worker.set()
        worker.join(timeout=2.0)

    assert not session_dir.exists()


def test_session_detects_target_exit_during_execution(tmp_path):
    alive = {"value": True}
    session_dir = tmp_path / "session-exit"
    session_dir.mkdir()
    session = reaper_host.ReaperSession(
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
        assert exc_info.value.code == "host_disconnected"
        assert "9999" in exc_info.value.message
    finally:
        session.close()
        t.join(timeout=2.0)


def test_create_manager_wires_session_runtime_version_and_scheduler_cleanup(monkeypatch):
    closed = []

    class FakeSession:
        runtime_version = "Lua 5.4 (REAPER 7.86/x64)"

        def close(self):
            closed.append(True)

    monkeypatch.setattr(reaper_host, "_attach_session", lambda pid: FakeSession())

    mgr = reaper_host.create_manager(
        CompanionTarget(pid=7777, instance_id="reaper-inst", executable=r"D:\REAPER\reaper.exe", context={})
    )
    assert mgr.host == "reaper"
    caps = mgr.create_execution()
    assert caps.runtime_version == "Lua 5.4 (REAPER 7.86/x64)"
    caps.scheduler.close()
    assert closed == [True]
