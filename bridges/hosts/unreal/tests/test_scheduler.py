import sys
import threading
from types import SimpleNamespace
import pytest

import flint_bridge.unreal as unreal_host
from flint_bridge.unreal import create_scheduler, dispatch_initialization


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
    assert len(fake.tickers) == 1
    assert len(fake.shutdowns) == 1

    worker = threading.Thread(target=scheduler.post, args=(lambda: calls.append(threading.get_ident()),))
    worker.start()
    worker.join(3)
    assert calls == []

    handle, (tick_cb, delay) = next(iter(fake.tickers.items()))
    assert delay == 0.0
    assert tick_cb(0.016) is True
    assert calls == [threading.get_ident()]

    scheduler.post(lambda: calls.append("pending"))
    scheduler.close()
    assert fake.unregistered_tickers == [handle]
    assert len(fake.unregistered_shutdowns) == 1
    assert calls[-1] == "pending"


def test_closing_inside_tick_returns_false_without_reentrant_unregister(monkeypatch):
    fake = FakeUnreal()
    monkeypatch.setitem(sys.modules, "unreal", fake)
    scheduler = create_scheduler()
    tick_cb, _ = next(iter(fake.tickers.values()))

    scheduler.post(scheduler.close)
    assert tick_cb(0.016) is False
    assert fake.unregistered_tickers == []


def test_shutdown_callback_disconnects_without_reentrant_unregister(monkeypatch):
    fake = FakeUnreal()
    monkeypatch.setitem(sys.modules, "unreal", fake)
    disconnected = []
    scheduler = create_scheduler()

    def fake_disconnect():
        disconnected.append(True)
        scheduler.close()
        return True

    monkeypatch.setattr(unreal_host, "manager", SimpleNamespace(disconnect=fake_disconnect))
    shutdown_cb = next(iter(fake.shutdowns.values()))
    shutdown_cb()

    assert disconnected == [True]
    assert fake.unregistered_shutdowns == []
    assert len(fake.unregistered_tickers) == 1


def test_dispatch_initialization_schedules_one_shot_ticker(monkeypatch):
    fake = FakeUnreal()
    monkeypatch.setitem(sys.modules, "unreal", fake)
    called = []

    dispatch_initialization(lambda: called.append("init"))
    assert len(fake.tickers) == 1
    cb, delay = next(iter(fake.tickers.values()))
    assert delay == 0.0
    assert cb(0.016) is False
    assert called == ["init"]


def test_rejects_non_editor_or_missing_ticker_api(monkeypatch):
    monkeypatch.setitem(sys.modules, "unreal", FakeUnreal(editor=False))
    with pytest.raises(RuntimeError, match="Unreal Editor"):
        create_scheduler()

    monkeypatch.setitem(sys.modules, "unreal", FakeUnreal(with_ticker=False))
    with pytest.raises(RuntimeError, match="register_ticker_callback"):
        create_scheduler()
    with pytest.raises(RuntimeError, match="register_ticker_callback"):
        dispatch_initialization(lambda: None)
