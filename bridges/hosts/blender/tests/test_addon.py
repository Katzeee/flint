import importlib.util
from pathlib import Path
import sys
from types import ModuleType, SimpleNamespace


def load_addon(monkeypatch, connect):
    addon_path = Path(__file__).resolve().parents[1] / "addon/__init__.py"
    spec = importlib.util.spec_from_file_location(
        "flint_blender", addon_path, submodule_search_locations=[str(addon_path.parent)]
    )
    addon = importlib.util.module_from_spec(spec)
    events = []
    registered = {}
    bpy = ModuleType("bpy")
    props = ModuleType("bpy.props")
    for name in ("BoolProperty", "IntProperty", "StringProperty", "PointerProperty"):
        setattr(props, name, lambda **kwargs: None)
    bpy.props = props
    bpy.types = SimpleNamespace(
        AddonPreferences=object,
        Operator=object,
        PropertyGroup=object,
        Panel=object,
        WindowManager=type("WindowManager", (), {}),
    )

    def registration_key(klass):
        return getattr(klass, "bl_idname", klass.__name__)

    bpy.utils = SimpleNamespace(
        register_class=lambda klass: registered.__setitem__(registration_key(klass), klass),
        unregister_class=lambda klass: registered.pop(registration_key(klass)),
    )
    preferences = SimpleNamespace(address="127.0.0.1", port=0, instance_name="Blender", token="")
    draft = SimpleNamespace(address="127.0.0.1", port=0, instance_name="Blender", token="")
    bpy.context = SimpleNamespace(
        window_manager=SimpleNamespace(flint_bridge_draft=draft, windows=[]),
        preferences=SimpleNamespace(addons={"flint_blender": SimpleNamespace(preferences=preferences)}),
    )
    timers = SimpleNamespace(
        register=lambda *args, **kwargs: None, is_registered=lambda *args: True, unregister=lambda *args: None
    )
    bpy.app = SimpleNamespace(timers=timers)
    manager = SimpleNamespace(
        connect=lambda **kwargs: events.append(("connect", kwargs)) or connect(),
        disconnect=lambda: events.append(("disconnect",)) or True,
        current=lambda: None,
    )
    monkeypatch.setitem(sys.modules, "bpy", bpy)
    monkeypatch.setitem(sys.modules, "bpy.props", props)
    monkeypatch.setitem(sys.modules, "flint_blender", addon)
    from flint_bridge.connection import settings as bridge_settings

    platform = ModuleType("flint_blender.flint_bridge")
    platform.__path__ = []
    platform.BridgeCreationError = BridgeCreationError
    connection = ModuleType("flint_blender.flint_bridge.connection")
    connection.__path__ = []
    monkeypatch.setitem(sys.modules, "flint_blender.flint_bridge", platform)
    monkeypatch.setitem(sys.modules, "flint_blender.flint_bridge.connection", connection)
    monkeypatch.setitem(sys.modules, "flint_blender.flint_bridge.connection.settings", bridge_settings)
    monkeypatch.setitem(sys.modules, "flint_blender.flint_bridge.blender", SimpleNamespace(manager=manager))
    spec.loader.exec_module(addon)
    return addon, bpy, events, preferences, draft, registered


class BridgeCreationError(RuntimeError):
    pass


def test_a_bridge_that_cannot_start_leaves_the_addon_usable(monkeypatch, capsys):
    attempts = []

    def occupied():
        attempts.append(True)
        if len(attempts) == 1:
            raise BridgeCreationError("Another Bridge already owns this process")

    addon, bpy, events, preferences, draft, registered = load_addon(monkeypatch, occupied)
    addon.register()
    try:
        assert "Another Bridge already owns this process" in capsys.readouterr().out
        assert registered["flint_blender"] is addon.FlintBridgePreferences
        assert registered["FLINT_PT_connection"] is addon.FLINT_PT_connection
        assert hasattr(bpy.types.WindowManager, "flint_bridge_draft")
        draft.port = 6330
        draft.token = " remote "
        apply = registered["flint_bridge.apply_settings"]()
        assert apply.execute(bpy.context) == {"FINISHED"}
        assert preferences.port == 6330
        assert preferences.token == "remote"
        assert len(events) == 1
        draft.port = 6331
        assert registered["flint_bridge.connect"]().execute(bpy.context) == {"FINISHED"}
    finally:
        addon.unregister()

    assert registered == {}
    assert not hasattr(bpy.types.WindowManager, "flint_bridge_draft")
    assert events == [
        ("connect", {"address": "127.0.0.1", "port": None, "name": "Blender", "token": ""}),
        ("connect", {"address": "127.0.0.1", "port": 6330, "name": "Blender", "token": "remote"}),
        ("disconnect",),
    ]
