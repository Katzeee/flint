import threading
from types import SimpleNamespace

import pytest

from flint_bridge import BridgeManager


@pytest.fixture
def integration(monkeypatch):
    class FakeBridge:
        def __init__(
            self,
            session,
            host,
            address,
            port,
            name,
            token,
            register_shutdown=None,
            on_shutdown=None,
            target=None,
        ):
            self.session = session
            self.host, self.address, self.port = host, address, port
            self.name, self.token = name, token
            self.target = target
            self.instance_id = target["instance_id"] if target is not None else "instance-1"
            self.busy = False
            self.status = {"session": {"state": "ready"}}
            self._on_shutdown = on_shutdown
            self._unregister_shutdown = (
                register_shutdown(lambda: self._on_shutdown(self)) if register_shutdown is not None else None
            )

        def replace_session(self, new_session):
            self.session = new_session
            self.status = {"session": {"state": "ready"}}

        def detach(self, reason="detached"):
            if self._unregister_shutdown is not None:
                unregister, self._unregister_shutdown = self._unregister_shutdown, None
                unregister()
            return True

        def apply_settings(self, address, port, name, token):
            self.address, self.port, self.name, self.token = address, port, name, token

        def check_running(self):
            pass

        def wait_until_connected(self, timeout):
            return True

        def stop(self):
            if self.busy:
                return False
            if self._unregister_shutdown is not None:
                unregister, self._unregister_shutdown = self._unregister_shutdown, None
                unregister()
            return True

    monkeypatch.setattr("flint_bridge.connection.bridge_manager.Bridge", FakeBridge)
    owner = BridgeManager("custom-host", object, lambda callback: callback())
    yield owner
    owner.disconnect()


def test_another_host_cannot_replace_or_control_the_existing_bridge(integration):
    first = integration.connect()
    other = BridgeManager(
        "another-host", lambda: pytest.fail("Created another host's capabilities"), integration.dispatch_initialization
    )
    with pytest.raises(RuntimeError):
        other.connect()
    with pytest.raises(RuntimeError):
        other.configure(port=6500)
    assert other.current() is None
    assert other.disconnect()
    assert integration.current() is first
    assert first.port is None


def test_registration_wait_uses_the_budget_remaining_after_initialization(monkeypatch, integration):
    first = integration.connect()
    waits = []
    first.wait_until_connected = lambda timeout: waits.append(timeout) or True
    clock = SimpleNamespace(now=100)

    def dispatch(callback):
        clock.now += 6
        callback()

    monkeypatch.setattr("flint_bridge.connection.bridge_manager.time", SimpleNamespace(monotonic=lambda: clock.now))
    owner = BridgeManager(integration.host, integration.create_session, dispatch)
    assert owner.attach(timeout=10) == first.instance_id
    assert waits == [4]


def test_attach_timeout_reports_running_initialization_without_discarding_it(monkeypatch, integration):
    started, release = threading.Event(), threading.Event()
    workers = []
    configure = BridgeManager.configure

    def delayed_configure(self, *args, **kwargs):
        started.set()
        assert release.wait(3)
        return configure(self, *args, **kwargs)

    def dispatch(callback):
        worker = threading.Thread(target=callback)
        workers.append(worker)
        worker.start()
        assert started.wait(3)

    monkeypatch.setattr(BridgeManager, "configure", delayed_configure)
    owner = BridgeManager(integration.host, integration.create_session, dispatch)
    try:
        with pytest.raises(TimeoutError, match="still in progress"):
            owner.attach(timeout=0)
    finally:
        release.set()
        for worker in workers:
            worker.join(3)
    assert owner.current() is not None


def test_shutdown_hook_disconnects_only_its_own_idle_instance(integration):
    callbacks, unregistered = [], []

    def register_shutdown(callback):
        callbacks.append(callback)
        return lambda: unregistered.append(callback)

    owner = BridgeManager(
        integration.host, integration.create_session, integration.dispatch_initialization, register_shutdown
    )
    first = owner.connect()
    first.busy = True
    callbacks[0]()
    assert owner.current() is first
    assert unregistered == []

    first.busy = False
    callbacks[0]()
    assert owner.current() is None
    assert unregistered == [callbacks[0]]

    second = owner.connect()
    # A late callback from the previous Bridge must not disconnect its replacement.
    callbacks[0]()
    assert owner.current() is second
    assert owner.disconnect()


def test_standard_builds_default_and_custom_host_managers():
    default_mgr = BridgeManager.standard("demo")
    session = default_mgr.create_session()
    try:
        assert default_mgr.host == "demo"
        called = []
        default_mgr.dispatch_initialization(lambda: called.append(True))
        assert called == [True]
    finally:
        session.close()

    class DummyScheduler:
        def close(self):
            pass

    custom_scheduler = DummyScheduler()
    custom_executor = object()
    custom_mgr = BridgeManager.standard(
        "custom",
        create_scheduler=lambda: custom_scheduler,
        create_executor=lambda: custom_executor,
        runtime_version="Lua 5.4",
    )
    custom_session = custom_mgr.create_session()
    assert custom_session.scheduler is custom_scheduler
    assert custom_session.executor is custom_executor
    assert custom_session.runtime_version == "Lua 5.4"

    python_mgr = BridgeManager.standard("py-custom", create_scheduler=lambda: custom_scheduler)
    python_session = python_mgr.create_session()
    assert python_session.scheduler is custom_scheduler
    assert python_session.runtime_version is None
    import io

    out, err = io.StringIO(), io.StringIO()
    compiled = python_session.prepare({"code": "print(6 * 7)"})
    python_session.submit(compiled, out, err)
    assert out.getvalue().strip() == "42"
    assert err.getvalue() == ""


def test_bridge_reports_custom_runtime_version_or_defaults_to_python(monkeypatch):
    from flint_bridge.connection.bridge import Bridge
    from flint_bridge.execution.session import ExecutionSession

    captured = []

    class FakeNativeCore:
        def __init__(self, config, session):
            captured.append(config)

        def set_stop_callback(self, callback):
            pass

    class DummyScheduler:
        def close(self):
            pass

    monkeypatch.setattr("flint_bridge.connection.bridge.NativeCore", FakeNativeCore)

    Bridge(ExecutionSession(object(), DummyScheduler(), runtime_version="Lua 5.4"), "reaper", "127.0.0.1", 1, "R")
    assert captured[-1]["runtime_version"] == "Lua 5.4"
    assert captured[-1]["initial_session_state"] == "ready"

    Bridge(ExecutionSession(object(), DummyScheduler()), "maya", "127.0.0.1", 1, "M")
    assert "Python" in captured[-1]["runtime_version"]
