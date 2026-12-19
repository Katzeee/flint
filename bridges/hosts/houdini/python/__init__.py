from .. import BridgeManager
from ..execution.scheduling import QtMainThread


def create_scheduler():
    import hou
    from hutil import Qt

    if not hou.isUIAvailable():
        raise RuntimeError("The Houdini Bridge requires an interactive session")
    return QtMainThread(Qt)


def namespace():
    import hou

    return {"hou": hou}


def dispatch_initialization(callback):
    import hou
    import hdefereval

    if not hou.isUIAvailable():
        raise RuntimeError("The Houdini Bridge requires an interactive session")
    hdefereval.executeDeferred(callback)


manager = BridgeManager.standard("houdini", create_scheduler, dispatch_initialization, namespace=namespace)
