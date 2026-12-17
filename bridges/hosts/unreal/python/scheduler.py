from ..execution.scheduling import CallbackQueue


class UnrealTickerQueue(CallbackQueue):
    """Drains posted callbacks on Unreal's Game Thread via FTSTicker."""

    def __init__(self, unreal_module):
        super().__init__()
        self._unreal = unreal_module
        self._closed = False
        self._handle = unreal_module.register_ticker_callback(self._tick, 0.0)

    def _tick(self, _delta_time):
        if self._closed:
            return False
        self.drain()
        return not self._closed

    def close(self):
        self._closed = True
        handle = self._handle
        self._handle = None
        if handle is not None:
            self._unreal.unregister_ticker_callback(handle)
        super().close()
