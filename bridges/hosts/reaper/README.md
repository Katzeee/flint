# REAPER Bridge

Flint attaches to a running `reaper.exe` instance on Windows through a supervised Python Companion Bridge that delivers a temporary Lua 5.4 bootstrap loop directly to that process's main `REAPERwnd` window via `WM_COPYDATA` (`0x100`) and verifies the connecting process ID over a one-shot local named pipe (`GetNamedPipeClientProcessId`). No REAPER extensions, configuration edits, `flint host prepare`, or host restarts are required.

## Attach & Execute

Discover running REAPER instances and attach to the target PID (works deterministically even with multiple REAPER instances open or minimized):

```text
flint apps --json
flint attach --pid <reaper-pid> --json
flint exec --instance-id <instance-id> --code "print(reaper.CountTracks(0))" --json
```

## Executing Code

Submitted code is standard REAPER Lua 5.4 running on the target REAPER instance's main thread using the official [ReaScript API](https://www.reaper.fm/sdk/reascript/reascripthelp.html). Flint injects no wrapper objects or implicit imports; `reaper` and the Lua 5.4 standard libraries are provided natively by REAPER, and additional modules are loaded explicitly with `require`.

```lua
local _, proj_path = reaper.EnumProjects(-1)
print("project:", proj_path, "tracks:", reaper.CountTracks(0))

reaper.Undo_BeginBlock()
reaper.InsertTrackInProject(0, reaper.CountTracks(0), 0)
reaper.Undo_EndBlock("Flint temp track", -1)
```

- Both `print(...)` and `reaper.ShowConsoleMsg(...)` stream to Flint `stdout` without opening REAPER's console window.
- Compile and runtime errors return Lua error codes (`lua_syntax` / `lua_runtime`) and Lua stack tracebacks without blocking REAPER with an error dialog.
- State assigned to globals persists across executions on the same attached instance and resets when detached or re-attached.
- Stopping Flint (`flint stop`) or exiting REAPER cleans up the temporary session directory and stops the in-host `reaper.defer` loop automatically.
