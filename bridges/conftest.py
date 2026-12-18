"""Expose host plugin Python directories as `flint_bridge.<id>` during pytest."""

from importlib.abc import MetaPathFinder
from importlib.machinery import PathFinder
from importlib.util import spec_from_file_location
from pathlib import Path
import sys
import tomllib


def _discover_host_packages():
    hosts_dir = Path(__file__).resolve().parent / "hosts"
    mapping = {}
    for manifest_path in sorted(hosts_dir.glob("*/host.toml")):
        manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
        attach = manifest.get("attach") or {}
        python_dir = attach.get("python_dir")
        if python_dir:
            mapping[f"flint_bridge.{manifest['id']}"] = manifest_path.parent / python_dir
    return mapping


class _HostPluginFinder(MetaPathFinder):
    def __init__(self, mapping):
        self._mapping = mapping

    def find_spec(self, fullname, path=None, target=None):
        directory = self._mapping.get(fullname)
        if directory is not None:
            init = directory / "__init__.py"
            if init.is_file():
                return spec_from_file_location(fullname, init, submodule_search_locations=[str(directory)])
        parent, _, _ = fullname.rpartition(".")
        if parent in self._mapping:
            return PathFinder.find_spec(fullname, [str(self._mapping[parent])])
        return None


_MAPPING = _discover_host_packages()
if _MAPPING:
    sys.meta_path.insert(0, _HostPluginFinder(_MAPPING))
