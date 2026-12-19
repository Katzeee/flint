from .. import BridgeManager
from .scheduler import UnrealTickerQueue


def create_scheduler():
    import unreal

    if not unreal.is_editor():
        raise RuntimeError("The Unreal Bridge requires an Unreal Editor process")
    if not hasattr(unreal, "register_ticker_callback"):
        raise RuntimeError("Unreal Python runtime does not expose unreal.register_ticker_callback")
    return UnrealTickerQueue(unreal)


def namespace():
    import unreal

    return {"unreal": unreal}


def dispatch_initialization(callback):
    """Schedule `callback` once on Unreal's Game Thread from any thread."""
    import unreal

    if not hasattr(unreal, "register_ticker_callback"):
        raise RuntimeError("Unreal Python runtime does not expose unreal.register_ticker_callback")
    pending = []

    def once(_delta_time):
        if pending:
            unreal.unregister_ticker_callback(pending.pop())
        callback()
        return False

    pending.append(unreal.register_ticker_callback(once, 0.0))


def register_shutdown(callback):
    import unreal

    if not hasattr(unreal, "register_python_shutdown_callback"):
        return lambda: None
    handle = unreal.register_python_shutdown_callback(callback)
    return lambda: unreal.unregister_python_shutdown_callback(handle)


manager = BridgeManager.standard(
    "unreal",
    create_scheduler,
    dispatch_initialization,
    namespace=namespace,
    register_shutdown=register_shutdown,
)
