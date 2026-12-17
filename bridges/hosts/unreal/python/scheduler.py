from ..execution.scheduling import CallbackQueue


class UnrealTickerQueue(CallbackQueue):
    """Drains posted callbacks on Unreal's Game Thread via FTSTicker."""

    def __init__(self, unreal_module, on_shutdown=None):
        super().__init__()
        self._unreal = unreal_module
        self._closed = False
        self._in_tick = False
        self._in_shutdown = False
        self._handle = unreal_module.register_ticker_callback(self._tick, 0.0)
        self._shutdown_handle = None
        if on_shutdown is not None and hasattr(unreal_module, "register_python_shutdown_callback"):
            self._shutdown_handle = unreal_module.register_python_shutdown_callback(
                lambda: self._handle_shutdown(on_shutdown)
            )

    def _tick(self, _delta_time):
        if self._closed:
            return False
        self._in_tick = True
        try:
            self.drain()
        finally:
            self._in_tick = False
        return not self._closed

    def _handle_shutdown(self, on_shutdown):
        self._in_shutdown = True
        try:
            on_shutdown()
        finally:
            self._in_shutdown = False

    def close(self):
        self._closed = True
        handle = self._handle
        self._handle = None
        if handle is not None and not self._in_tick:
            self._unreal.unregister_ticker_callback(handle)
        shutdown_handle = self._shutdown_handle
        self._shutdown_handle = None
        if shutdown_handle is not None and not self._in_shutdown:
            self._unreal.unregister_python_shutdown_callback(shutdown_handle)
        super().close()
