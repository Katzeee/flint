"""Maya user settings and connection controls for the Flint plug-in."""

import maya.cmds as cmds
import maya.utils
from flint_bridge import BridgeCreationError
from flint_bridge.connection.settings import normalize_port
from flint_bridge.maya import manager

_KEYS = {
    "address": ("flint_bridge_address", "127.0.0.1"),
    "port": ("flint_bridge_port", None),
    "name": ("flint_instance_name", "Maya"),
    "token": ("flint_bridge_token", ""),
}
_MENU = "FlintBridgeMenu"
_loaded = False
_dialog = None


def settings():
    values = {}
    for field, (key, default) in _KEYS.items():
        values[field] = cmds.optionVar(query=key) if cmds.optionVar(exists=key) else default
    values["port"] = normalize_port(values["port"])
    return values


def apply_settings(address, port, name, token):
    """Persist settings for the next connection."""
    cmds.optionVar(stringValue=(_KEYS["address"][0], address))
    if port is None:
        if cmds.optionVar(exists=_KEYS["port"][0]):
            cmds.optionVar(remove=_KEYS["port"][0])
    else:
        cmds.optionVar(intValue=(_KEYS["port"][0], int(port)))
    cmds.optionVar(stringValue=(_KEYS["name"][0], name))
    cmds.optionVar(stringValue=(_KEYS["token"][0], token))


def reconnect():
    return manager.reconnect()


def show_settings(*_):
    from flint_bridge.qt import resolve_qt

    qt = resolve_qt(fallback="PySide2")
    QtWidgets = qt.QtWidgets
    from maya import OpenMayaUI

    if qt.binding == "PySide6":
        from shiboken6 import wrapInstance
    else:
        from shiboken2 import wrapInstance
    from flint_bridge.ui.connection_panel import ConnectionPanel

    global _dialog
    if _dialog is not None:
        _dialog.close()
    parent = wrapInstance(int(OpenMayaUI.MQtUtil.mainWindow()), QtWidgets.QWidget)
    _dialog = ConnectionPanel(
        settings,
        lambda: manager.current().status if manager.current() else None,
        apply_settings,
        lambda: manager.connect(**settings()),
        manager.disconnect,
        parent,
    )
    _dialog.show()


def _install_menu():
    if not _loaded or cmds.about(batch=True) or cmds.menu(_MENU, exists=True):
        return
    cmds.menu(_MENU, label="Flint", parent="MayaWindow", tearOff=True)
    cmds.menuItem(label="Connection Settings", parent=_MENU, command=show_settings)


def initialize():
    global _loaded
    try:
        manager.connect(**settings())
    except BridgeCreationError as error:
        # The settings panel stays available so the user can start it with Connect.
        cmds.warning("Flint Bridge did not start: {}".format(error))
    _loaded = True
    maya.utils.executeDeferred(_install_menu)


def uninitialize():
    global _loaded, _dialog
    if not manager.disconnect():
        raise RuntimeError("Flint Bridge is still executing host code")
    _loaded = False
    if _dialog is not None:
        _dialog.close()
        _dialog = None
    if cmds.menu(_MENU, exists=True):
        cmds.deleteUI(_MENU)
