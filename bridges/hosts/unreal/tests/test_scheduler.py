import sys
import threading
import pytest

from flint_bridge.unreal import create_scheduler, dispatch_initialization, register_shutdown


class FakeUnreal:
    def __init__(self, editor=True, with_ticker=True):
        self._editor = editor
        self.tickers = {}
        self.shutdowns = {}
        self._next_id = 0
        self.unregistered_tickers = []
        self.unregistered_shutdowns = []
        if with_ticker:
            self.register_ticker_callback = self._register_ticker
            self.unregister_ticker_callback = self._unregister_ticker

    def is_editor(self):
        return self._editor

    def _register_ticker(self, callback, delay=0.0):
        self._next_id += 1
        handle = ("ticker", self._next_id)
        self.tickers[handle] = (callback, delay)
        return handle

    def _unregister_ticker(self, handle):
        self.unregistered_tickers.append(handle)
        self.tickers.pop(handle, None)

    def register_python_shutdown_callback(self, callback):
        self._next_id += 1
        handle = ("shutdown", self._next_id)
        self.shutdowns[handle] = callback
        return handle

    def unregister_python_shutdown_callback(self, handle):
        self.unregistered_shutdowns.append(handle)
        self.shutdowns.pop(handle, None)


def test_ticker_drains_posted_callbacks_and_cleans_up_on_close(monkeypatch):
    fake = FakeUnreal()
    monkeypatch.setitem(sys.modules, "unreal", fake)
    calls = []

    scheduler = create_scheduler()
    handle, (tick_cb, delay) = next(iter(fake.tickers.items()))
    assert delay == 0.0

    worker = threading.Thread(target=scheduler.post, args=(lambda: calls.append(threading.get_ident()),))
    worker.start()
    worker.join(3)
    assert calls == []

    assert tick_cb(0.016) is True
    assert calls == [threading.get_ident()]

    scheduler.post(lambda: calls.append("pending"))
    scheduler.close()
    assert fake.unregistered_tickers == [handle]
    assert calls[-1] == "pending"


def test_dispatch_initialization_and_shutdown_registration_clean_up_handles(monkeypatch):
    fake = FakeUnreal()
    monkeypatch.setitem(sys.modules, "unreal", fake)
    called = []

    dispatch_initialization(lambda: called.append("init"))
    handle, (cb, delay) = next(iter(fake.tickers.items()))
    assert delay == 0.0
    assert cb(0.016) is False
    assert called == ["init"]
    assert fake.unregistered_tickers == [handle]

    unregister = register_shutdown(lambda: called.append("shutdown"))
    shutdown_handle, shutdown_cb = next(iter(fake.shutdowns.items()))
    shutdown_cb()
    unregister()
    assert called[-1] == "shutdown"
    assert fake.unregistered_shutdowns == [shutdown_handle]


def test_rejects_non_editor_or_missing_ticker_api(monkeypatch):
    monkeypatch.setitem(sys.modules, "unreal", FakeUnreal(editor=False))
    with pytest.raises(RuntimeError, match="Unreal Editor"):
        create_scheduler()

    monkeypatch.setitem(sys.modules, "unreal", FakeUnreal(with_ticker=False))
    with pytest.raises(RuntimeError, match="register_ticker_callback"):
        create_scheduler()
    with pytest.raises(RuntimeError, match="register_ticker_callback"):
        dispatch_initialization(lambda: None)
