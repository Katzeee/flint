from .. import BridgeManager
from ..execution.scheduling import QtMainThread, dispatch_to_main_thread
from ..qt import resolve_qt


def create_scheduler():
    import pymxs

    pymxs.runtime.maxVersion()
    return QtMainThread(resolve_qt(fallback="PySide2"))


def dispatch_initialization(callback):
    dispatch_to_main_thread(callback, resolve_qt(fallback="PySide2"))


manager = BridgeManager.standard("max", create_scheduler, dispatch_initialization)
