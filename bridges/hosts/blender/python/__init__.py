from .. import BridgeManager
from .scheduler import BlenderTimerQueue


def create_scheduler():
    import threading

    if threading.current_thread() is not threading.main_thread():
        raise RuntimeError("Connect the Blender Bridge on Blender's main thread")
    import bpy

    return BlenderTimerQueue(bpy.app.timers)


def dispatch_initialization(callback):
    """Run `callback` once on Blender's main thread from any thread."""
    import bpy

    def once():
        callback()
        return None

    bpy.app.timers.register(once, first_interval=0.0)


manager = BridgeManager.standard("blender", create_scheduler, dispatch_initialization)
