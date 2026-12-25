# Houdini Bridge

Use `flint apps` to find Houdini's PID, then attach directly:

```text
flint attach --pid <pid>
```

Keep Houdini open and responsive while running Python code through Flint. Import `hou` explicitly to work with the current scene. Connecting through `hython` or Houdini Engine is not supported.
