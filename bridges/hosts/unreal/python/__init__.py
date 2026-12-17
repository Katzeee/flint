from .. import BridgeManager
from ..execution.capabilities import ExecutionCapabilities
from ..execution.executor import CodeExecutor
from .scheduler import UnrealTickerQueue


def create_scheduler():
    import unreal

    if not unreal.is_editor():
        raise RuntimeError("The Unreal Bridge requires an Unreal Editor process")
    if not hasattr(unreal, "register_ticker_callback"):
        raise RuntimeError("Unreal Python runtime does not expose unreal.register_ticker_callback")
    return UnrealTickerQueue(unreal, on_shutdown=lambda: manager.disconnect())


def dispatch_initialization(callback):
    """Schedule `callback` once on Unreal's Game Thread from any thread."""
    import unreal

    if not hasattr(unreal, "register_ticker_callback"):
        raise RuntimeError("Unreal Python runtime does not expose unreal.register_ticker_callback")

    def once(_delta_time):
        callback()
        return False

    unreal.register_ticker_callback(once, 0.0)


def create_execution():
    import unreal

    return ExecutionCapabilities(CodeExecutor({"unreal": unreal}), create_scheduler())


manager = BridgeManager("unreal", create_execution, dispatch_initialization)
