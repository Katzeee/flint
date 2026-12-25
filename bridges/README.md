# Bridges

For host-specific behavior, follow the guides for [Maya](hosts/maya/README.md), [3ds Max](hosts/max/README.md), [Blender](hosts/blender/README.md), [Houdini](hosts/houdini/README.md), [Unity](hosts/unity/README.md), [Unreal Engine](hosts/unreal/README.md), [Wwise](hosts/wwise/README.md), [REAPER](hosts/reaper/README.md), or [standalone Python](hosts/standalone_python/README.md).

Start the backend with `flint start`, discover running hosts with `flint apps`, and connect with `flint attach --pid <pid>`. Confirm that the instance's entry in `flint apps --json` has `execution_ready: true`, then follow the [execution guide](../README.md#execute-and-inspect) to submit code and inspect results.

For standalone processes or programmatic connections (including connecting to a remote backend), export a language Bridge bundle with `flint bridge export python` or `flint bridge export dotnet`. Leave the port and token unset to use this machine's running backend; pass a remote backend's address, port, and token from Settings or `flint status` / `flint bridge token` to connect across machines.
