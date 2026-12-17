# Unreal Engine Bridge

Use Flint to run Python code in Unreal Editor on Windows x64 through Unreal's built-in `PythonScriptPlugin` (`unreal` module).

## Connect

No Flint plugin installation is required. Keep `PythonScriptPlugin` enabled in the project (enabled automatically in standard Unreal Engine 5.7 projects via default plugins).

Use `flint apps` to find the running `UnrealEditor.exe` PID, then attach directly:

```text
flint attach --pid <pid>
```

## Run code

Submit Python code; `unreal` is available in the execution namespace and runs on the Editor's Game Thread:

```python
print(unreal.SystemLibrary.get_engine_version())
```

Keep the Editor open and responsive while running code through Flint. When the Editor exits, the Bridge disconnects before Python shuts down.
