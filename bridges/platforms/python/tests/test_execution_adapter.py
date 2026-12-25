from concurrent.futures import Future
import ctypes
import gc
import json
import threading
import weakref

import pytest

from flint_bridge.connection.execution_adapter import ExecutionAdapter
from flint_bridge.connection.execution_binding import RELEASE
from flint_bridge.execution.session import ExecutionError, ExecutionSession


class BridgeApi:
    """Records what the execution adapter reports to the core for each step."""

    def __init__(self):
        self.events = []
        self.runs = []

    def flint_step_run(self, step):
        self.runs.append(step)

    def flint_step_output(self, step, out, out_len, err, err_len):
        self.events.append(("output", step, out[:out_len].decode(), err[:err_len].decode()))
        return True

    def flint_step_succeed(self, step, result_id):
        self.events.append(("succeed", step, result_id))

    def flint_step_fail(self, step, code, message, trace):
        decoded_code = code.decode() if isinstance(code, bytes) else code
        self.events.append(("fail", step, trace.decode(), decoded_code, message.decode()))


class Scheduler:
    def __init__(self):
        self.posted = []

    def post(self, callback):
        self.posted.append(callback)

    def close(self):
        pass


@pytest.fixture
def bound():
    registrations = {}

    def create(executor, scheduler=None):
        bridge_api = BridgeApi()
        execution_adapter = ExecutionAdapter(bridge_api, ExecutionSession(executor, scheduler or Scheduler()))
        # The native owner holds an address, not a Python callback that would pin the execution adapter itself.
        release = RELEASE(ctypes.cast(execution_adapter.execution_binding.release, ctypes.c_void_p).value)
        registrations[execution_adapter.execution_binding.context] = release, weakref.ref(execution_adapter)
        return bridge_api, execution_adapter, execution_adapter.execution_binding

    def release(context):
        callback, reference = registrations.pop(context)
        if reference() is not None:
            callback(context)

    create.release = release
    yield create
    for context in list(registrations):
        release(context)


def request(code="code"):
    return json.dumps({"code": code, "filename": None}).encode()


def test_synchronous_steps_pass_the_prepared_result_to_run_and_stream_output(bound):
    values = []

    class PreparedResult:
        def __init__(self, code):
            self.code = code

    class Executor:
        def prepare(self, request):
            value = PreparedResult(request["code"].upper())
            values.append(weakref.ref(value))
            return value

        def run(self, prepared_result, out, err):
            out.write(prepared_result.code + "\0🙂")
            err.write("错误")

    bridge_api, execution_adapter, execution_binding = bound(Executor())
    execution_binding.prepare(execution_binding.context, request(), 1)
    gc.collect()
    assert values[0]() is not None
    [(_, _, result_id)] = bridge_api.events
    execution_binding.run(execution_binding.context, result_id, 2)
    events = bridge_api.events[1:]
    output = [event for event in events if event[0] == "output"]
    assert all(event[1] == 2 for event in output)
    assert "".join(event[2] for event in output) == "CODE\0🙂"
    assert "".join(event[3] for event in output) == "错误"
    assert [event for event in events if event[0] != "output"] == [("succeed", 2, 0)]
    assert events[-1] == ("succeed", 2, 0)
    gc.collect()
    assert values[0]() is None


def test_futures_complete_steps_later_from_another_thread(bound):
    preparing, running = Future(), Future()

    class Executor:
        def prepare(self, request):
            return preparing

        def run(self, prepared_result, out, err):
            out.write(prepared_result)
            return running

    bridge_api, execution_adapter, execution_binding = bound(Executor())
    execution_binding.prepare(execution_binding.context, request(), 1)
    assert bridge_api.events == []
    worker = threading.Thread(target=preparing.set_result, args=("ready",), daemon=True)
    worker.start()
    worker.join(3)
    assert not worker.is_alive()
    execution_binding.run(execution_binding.context, bridge_api.events[0][2], 2)
    assert bridge_api.events[-1] == ("output", 2, "ready", "")
    running.set_exception(ValueError("EXPECTED"))
    assert bridge_api.events[-1][:2] == ("fail", 2)
    assert "ValueError: EXPECTED" in bridge_api.events[-1][2]
    assert bridge_api.events[-1][3:] == (None, "EXPECTED")


def test_failures_carry_tracebacks(bound):
    streams = []

    class Executor:
        def prepare(self, request):
            if request["code"] == "bad":
                raise SyntaxError("EXPECTED")
            return request

        def run(self, prepared_result, out, err):
            streams.append(out)
            raise SystemExit(0)

    bridge_api, execution_adapter, execution_binding = bound(Executor())
    execution_binding.prepare(execution_binding.context, request("bad"), 1)
    assert bridge_api.events[0][:2] == ("fail", 1) and "SyntaxError: EXPECTED" in bridge_api.events[0][2]
    assert bridge_api.events[0][3:] == (None, "EXPECTED")
    execution_binding.prepare(execution_binding.context, request(), 2)
    execution_binding.run(execution_binding.context, bridge_api.events[1][2], 3)
    assert bridge_api.events[2][:2] == ("fail", 3) and "SystemExit" in bridge_api.events[2][2]
    with pytest.raises(TypeError):
        streams[0].write(b"bytes")


def test_discard_drops_the_prepared_result_and_release_ends_registration(bound):
    values = []

    class PreparedResult:
        pass

    class Executor(Idle):
        def prepare(self, request):
            value = PreparedResult()
            values.append(weakref.ref(value))
            return value

    bridge_api, execution_adapter, execution_binding = bound(Executor())
    execution_binding.prepare(execution_binding.context, request(), 1)
    gc.collect()
    assert values[0]() is not None
    execution_binding.discard(execution_binding.context, bridge_api.events[0][2])
    gc.collect()
    assert values[0]() is None
    registered = weakref.ref(execution_adapter)
    context = execution_binding.context
    del execution_binding, execution_adapter
    gc.collect()
    assert registered() is not None
    bound.release(context)

    # Releasing a later registration advances past the first release callback's lifetime.
    _, replacement, _ = bound(Idle())
    bound.release(replacement.execution_binding.context)
    gc.collect()
    assert registered() is None


class Idle:
    def run(self, prepared_result, out, err):
        pass


def test_post_hands_the_step_to_the_scheduler_and_reports_refusal(bound):
    scheduler = Scheduler()
    bridge_api, execution_adapter, execution_binding = bound(Idle(), scheduler)
    assert execution_binding.post(execution_binding.context, 41)
    scheduler.posted[0]()
    assert bridge_api.runs == [41]

    class Closed(Scheduler):
        def post(self, callback):
            raise RuntimeError("closed")

    bridge_api, execution_adapter, execution_binding = bound(Idle(), Closed())
    assert not execution_binding.post(execution_binding.context, 42)
    bound.release(execution_binding.context)


def test_execution_error_passes_host_code_message_and_traceback_for_sync_and_future(bound):
    pending = Future()

    class ForeignExecutor:
        def prepare(self, req):
            if req["code"] == "syntax":
                raise ExecutionError(
                    "unexpected symbol near '}'", traceback='[string "probe.lua"]:1: syntax error', code="lua_syntax"
                )
            return req

        def run(self, prepared_result, out, err):
            if prepared_result["code"] == "sync":
                raise ExecutionError(
                    "attempt to index a nil value", traceback="stack traceback:\n\tprobe.lua:4: in main chunk"
                )
            return pending

    bridge_api, _, binding = bound(ForeignExecutor())
    binding.prepare(binding.context, request("syntax"), 1)
    assert bridge_api.events[-1] == (
        "fail",
        1,
        '[string "probe.lua"]:1: syntax error',
        "lua_syntax",
        "unexpected symbol near '}'",
    )

    binding.prepare(binding.context, request("sync"), 2)
    binding.run(binding.context, bridge_api.events[-1][2], 3)
    assert bridge_api.events[-1] == (
        "fail",
        3,
        "stack traceback:\n\tprobe.lua:4: in main chunk",
        None,
        "attempt to index a nil value",
    )

    binding.prepare(binding.context, request("async"), 4)
    binding.run(binding.context, bridge_api.events[-1][2], 5)
    pending.set_exception(ExecutionError("boom", traceback="stack traceback:\n\tasync.lua:9", code="lua_runtime"))
    assert bridge_api.events[-1] == (
        "fail",
        5,
        "stack traceback:\n\tasync.lua:9",
        "lua_runtime",
        "boom",
    )


def test_execution_adapter_bridges_session_lost_and_replace_session(bound):
    class TrackingCore:
        def __init__(self):
            self.reports = []

        def report_session_state(self, state, *, code=None, message=None, runtime_version=None):
            self.reports.append((state, code, message, runtime_version))
            return True

    class LostableSession(ExecutionSession):
        def __init__(self, runtime_version=None, initial_state="ready"):
            super().__init__(Idle(), Scheduler(), runtime_version=runtime_version, initial_state=initial_state)
            self.closed_count = 0

        def trigger_lost(self, code, message):
            self._mark_lost(code, message)

        def trigger_ready(self, runtime_version=None):
            self._mark_ready(runtime_version)

        def close(self):
            self.closed_count += 1
            super().close()

    core = TrackingCore()
    first = LostableSession(runtime_version="Lua 5.4", initial_state="starting")
    adapter = ExecutionAdapter(BridgeApi(), first)
    adapter.attach_core(core)

    first.trigger_ready("Lua 5.4 (REAPER 7.86)")
    assert core.reports[-1] == ("ready", None, None, "Lua 5.4 (REAPER 7.86)")

    first.trigger_lost("reaper_lua_stopped", "heartbeat_timeout")
    assert core.reports[-1] == ("lost", "reaper_lua_stopped", "heartbeat_timeout", None)

    second = LostableSession(runtime_version="Lua 5.4 (REAPER 7.87)")
    adapter.replace_session(second)
    assert first.closed_count == 1
    assert core.reports[-1] == ("ready", None, None, "Lua 5.4 (REAPER 7.87)")
    # Late lost on old session must be ignored.
    first.trigger_lost("stale", "stale")
    assert core.reports[-1] == ("ready", None, None, "Lua 5.4 (REAPER 7.87)")
    adapter.detach_session()
    second.close()

    # Transitioning Starting -> Ready before attach_core must still sync to core.
    raced_core = TrackingCore()
    raced = LostableSession(runtime_version="Lua 5.4", initial_state="starting")
    raced_adapter = ExecutionAdapter(BridgeApi(), raced)
    raced.trigger_ready("Lua 5.4 (REAPER 7.88)")
    raced_adapter.attach_core(raced_core)
    assert raced_core.reports[-1] == ("ready", None, None, "Lua 5.4 (REAPER 7.88)")
    raced_adapter.detach_session()
    raced.close()
