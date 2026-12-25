"""Translate the core's host callbacks into Python calls and completions."""

import _thread
from concurrent.futures import Future
import itertools
import json
import traceback

from ..execution.session import ExecutionError, SESSION_STATE_LOST, SESSION_STATE_READY, SESSION_STATE_STARTING
from .execution_binding import ExecutionBinding, POST, PREPARE, RUN, DISCARD, RELEASE

# The core may call back until it releases the registration. A released adapter
# outlives its own release call, whose callback object must not be freed mid-call.
_execution_adapters = {}
_released_execution_adapters = []


class _Output:
    def __init__(self, bridge_api, step, stderr):
        self._bridge_api, self._step, self._stderr = bridge_api, step, stderr

    def write(self, text):
        if not isinstance(text, str):
            raise TypeError("write() argument must be str, not " + type(text).__name__)
        data = text.encode("utf-8", "replace")
        out, err = (b"", data) if self._stderr else (data, b"")
        self._bridge_api.flint_step_output(self._step, out, len(out), err, len(err))
        return len(text)

    def flush(self):
        pass

    def isatty(self):
        return False


class ExecutionAdapter:
    """Holds Python references for the core and bridges ExecutionSession events to core."""

    def __init__(self, bridge_api, session):
        self._bridge_api = bridge_api
        self._lock = _thread.allocate_lock()
        self._session = session
        self._core = None
        self._unsub_lost = None
        self._unsub_ready = None
        self._session_event_listeners = []
        self._prepared_results = {}
        self._result_ids = itertools.count(1)
        self.execution_binding = ExecutionBinding(
            id(self),
            POST(self._on_post),
            PREPARE(self._on_prepare),
            RUN(self._on_run),
            DISCARD(self._on_discard),
            RELEASE(self._on_release),
        )
        _execution_adapters[id(self)] = self

    def attach_core(self, core):
        with self._lock:
            self._core = core
            session = self._session
        self._bind_session_events(session)

    def on_session_event(self, callback):
        with self._lock:
            self._session_event_listeners.append(callback)

        def unregister():
            with self._lock:
                try:
                    self._session_event_listeners.remove(callback)
                except ValueError:
                    pass

        return unregister

    def _emit_session_event(self, event):
        with self._lock:
            listeners = list(self._session_event_listeners)
        for listener in listeners:
            try:
                listener(event)
            except BaseException:
                traceback.print_exc()

    def _bind_session_events(self, session):
        def handle_lost(code, message):
            with self._lock:
                if self._session is not session:
                    return
                core = self._core
            if core is not None:
                core.report_session_state(SESSION_STATE_LOST, code=code, message=message)
            self._emit_session_event({"state": SESSION_STATE_LOST, "code": code, "message": message})

        def handle_ready(runtime_version):
            with self._lock:
                if self._session is not session:
                    return
                core = self._core
            if core is not None:
                core.report_session_state(SESSION_STATE_READY, runtime_version=runtime_version)
            self._emit_session_event({"state": SESSION_STATE_READY, "runtime_version": runtime_version})

        unsub_lost = session.on_lost(handle_lost)
        unsub_ready = session.on_ready(handle_ready)
        with self._lock:
            if self._session is session:
                self._unsub_lost = unsub_lost
                self._unsub_ready = unsub_ready
                return
        unsub_lost()
        unsub_ready()

    def _unbind_current_listeners(self):
        with self._lock:
            unsub_lost, self._unsub_lost = self._unsub_lost, None
            unsub_ready, self._unsub_ready = self._unsub_ready, None
        if unsub_lost is not None:
            unsub_lost()
        if unsub_ready is not None:
            unsub_ready()

    def replace_session(self, new_session):
        """Swap in a new ExecutionSession on the live BridgeCore and sync its state."""
        self._unbind_current_listeners()
        with self._lock:
            old_session = self._session
            self._session = new_session
            self._prepared_results.clear()
            core = self._core
        try:
            old_session.close()
        except BaseException:
            traceback.print_exc()
        self._bind_session_events(new_session)
        if core is not None:
            state = new_session.state
            if state == SESSION_STATE_READY:
                core.report_session_state(SESSION_STATE_READY, runtime_version=new_session.runtime_version)
            elif state == SESSION_STATE_STARTING:
                core.report_session_state(SESSION_STATE_STARTING)
            elif state == SESSION_STATE_LOST:
                reason = new_session.lost_reason or ("host_session_lost", "host execution session was lost")
                core.report_session_state(SESSION_STATE_LOST, code=reason[0], message=reason[1])

    def detach_session(self):
        self._unbind_current_listeners()
        with self._lock:
            self._core = None

    def _current_session(self):
        with self._lock:
            return self._session

    def _on_post(self, context, step):
        try:
            session = self._current_session()
            session.scheduler.post(lambda: self._bridge_api.flint_step_run(step))
            return True
        except BaseException:
            traceback.print_exc()
            return False

    def _on_prepare(self, context, request, step):
        session = self._current_session()

        def on_prepared(prepared_result):
            result_id = next(self._result_ids)
            self._prepared_results[result_id] = prepared_result
            self._bridge_api.flint_step_succeed(step, result_id)

        self._call(step, lambda: session.prepare(json.loads(request.decode("utf-8"))), on_prepared)

    def _on_run(self, context, result_id, step):
        session = self._current_session()
        prepared_result = self._prepared_results.pop(result_id)
        self._call(
            step,
            lambda: session.submit(
                prepared_result, _Output(self._bridge_api, step, False), _Output(self._bridge_api, step, True)
            ),
            lambda value: self._bridge_api.flint_step_succeed(step, 0),
        )

    def _on_discard(self, context, result_id):
        self._prepared_results.pop(result_id, None)

    def _on_release(self, context):
        self._unbind_current_listeners()
        _released_execution_adapters[:] = [_execution_adapters.pop(context, None)]

    def _call(self, step, invoke, done):
        try:
            result = invoke()
        except BaseException as error:
            self._fail(step, error)
            return
        if isinstance(result, Future):
            result.add_done_callback(lambda future: self._settle(step, future, done))
        else:
            done(result)

    def _settle(self, step, future, done):
        try:
            value = future.result()
        except BaseException as error:
            self._fail(step, error)
            return
        done(value)

    def _fail(self, step, error):
        if isinstance(error, ExecutionError):
            code = error.code.encode("utf-8", "replace") if error.code else None
            message = error.message.encode("utf-8", "replace")
            trace_bytes = error.traceback.encode("utf-8", "replace")
        else:
            code = None
            message = str(error).encode("utf-8", "replace")
            trace_bytes = "".join(traceback.format_exception(type(error), error, error.__traceback__)).encode(
                "utf-8", "replace"
            )
        self._bridge_api.flint_step_fail(step, code, message, trace_bytes)
