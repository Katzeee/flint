# Wwise Bridge

Flint attaches to a running `Wwise.exe` (or headless `WwiseConsole.exe waapi-server`) through a supervised Python Companion Bridge bound to that process's WAAPI WAMP endpoint. No Wwise plugin installation is required.

## Prepare & Attach

Flint resolves Python for Companion hosts in order: `FLINT_PYTHON` → bundled/managed runtime (`runtimes/python/` next to `flint.exe` or in Flint's local data directory) → system Python 3.9+.

Prepare the isolated `waapi-client` environment once on the target workstation:

```text
flint host prepare wwise
```

Then discover and attach to the running Wwise process:

```text
flint apps --json
flint attach --pid <wwise-pid>
```

## Executing Code

Submitted code is standard Python using the official [`waapi-client`](https://github.com/audiokinetic/waapi-client-python) API. `WaapiClient()` automatically connects to the exact Wwise instance you attached to (even on custom or multi-instance WAMP ports):

```python
from waapi import WaapiClient

with WaapiClient() as client:
    info = client.call("ak.wwise.core.getInfo")
    project = client.call("ak.wwise.core.getProjectInfo")
    print(info["version"]["displayName"], project["name"])
```

### Practical WAAPI Tips

- Query `ak.wwise.core.getProjectInfo` (`defaultWorkUnits`) instead of hardcoding root paths such as `\Actor-Mixer Hierarchy` vs `\Containers` across Wwise versions.
- Use `ak.wwise.waapi.getSchema` to inspect exact function arguments and `ak.wwise.core.object.get` with WAQL (`{"waql": "$ from type Sound"}`) for object queries.
- Wrap batch mutations in `ak.wwise.core.undo.beginGroup` / `endGroup` (with `cancelGroup` on error); prefer `with WaapiClient() as client:` so abnormal exits auto-close the WAMP session and roll back uncommitted undo groups.
