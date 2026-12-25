-- Flint REAPER in-host Lua bridge loop.
-- Prepended with `local FLINT_CONFIG = { pipe = ..., token = ..., dir = ... }` at launch.

local config = FLINT_CONFIG
if not config or not config.pipe or not config.token or not config.dir then
  return
end

local function read_file(path)
  local f = io.open(path, "rb")
  if not f then
    return nil
  end
  local data = f:read("*a")
  f:close()
  return data
end

local function write_file_atomic(tmp_path, dst_path, data)
  local f = io.open(tmp_path, "wb")
  if not f then
    return false
  end
  f:write(data)
  f:close()
  os.remove(dst_path)
  if os.rename(tmp_path, dst_path) ~= nil then
    return true
  end
  local direct = io.open(dst_path, "wb")
  if not direct then
    return false
  end
  direct:write(data)
  direct:close()
  os.remove(tmp_path)
  return true
end

local function encode_frame(fields)
  local parts = {}
  for k, v in pairs(fields) do
    local s = tostring(v or "")
    parts[#parts + 1] = k .. " " .. tostring(#s) .. "\n" .. s .. "\n"
  end
  return table.concat(parts)
end

local function decode_frame(data)
  local fields = {}
  local pos = 1
  local total = #data
  while pos <= total do
    local nl = string.find(data, "\n", pos, true)
    if not nl then
      break
    end
    local header = string.sub(data, pos, nl - 1)
    local key, len_str = string.match(header, "^([%w_]+) (%d+)$")
    if not key then
      break
    end
    local len = tonumber(len_str)
    local val_start = nl + 1
    local val_end = val_start + len - 1
    fields[key] = string.sub(data, val_start, val_end)
    pos = val_end + 2
  end
  return fields
end

local function first_line(text)
  local s = tostring(text or "")
  local nl = string.find(s, "\n", 1, true)
  local line = nl and string.sub(s, 1, nl - 1) or s
  return (string.gsub(line, "\r$", ""))
end

local function now_precise()
  if reaper and reaper.time_precise then
    return reaper.time_precise()
  end
  return os.clock()
end

-- One-shot handshake over the Windows named pipe so Companion verifies our kernel PID.
local handshake = encode_frame({
  token = config.token,
  reaper_version = reaper.GetAppVersion(),
  lua_version = _VERSION,
})
local pipe = io.open(config.pipe, "wb")
if not pipe then
  return
end
pipe:write(handshake)
pipe:close()

local sep = string.sub(config.dir, -1)
if sep ~= "\\" and sep ~= "/" then
  config.dir = config.dir .. "\\"
end

local req_path = config.dir .. "req.ready"
local res_tmp_path = config.dir .. "res.tmp"
local res_path = config.dir .. "res.ready"
local stop_path = config.dir .. "stop.flag"
local stopped_tmp_path = config.dir .. "stopped.tmp"
local stopped_path = config.dir .. "stopped.flag"
local hb_path = config.dir .. "heartbeat.txt"
local lua_hb_tmp_path = config.dir .. "lua_heartbeat.tmp"
local lua_hb_path = config.dir .. "lua_heartbeat.txt"

local HB_CHECK_INTERVAL = 1.0
local HB_GRACE_SECONDS = 15.0
local LUA_HB_INTERVAL = 2.0

-- Persistent per-instance user environment inheriting REAPER's native globals without extra symbols.
local user_env = setmetatable({}, { __index = _G })
local stopped = false
local last_hb_seen = now_precise()
local last_hb_check = last_hb_seen
local last_lua_hb_write = 0.0
local last_hb_value = read_file(hb_path)

local function mark_stopped(reason, detail)
  if stopped then
    return
  end
  stopped = true
  local payload = encode_frame({
    reason = reason or "atexit",
    detail = detail or "",
    timestamp = string.format("%.3f", os.time()),
  })
  write_file_atomic(stopped_tmp_path, stopped_path, payload)
end

reaper.atexit(function()
  mark_stopped("atexit", "reaper deferred script terminated")
end)

local function write_lua_heartbeat(now)
  if (now - last_lua_hb_write) < LUA_HB_INTERVAL then
    return
  end
  last_lua_hb_write = now
  write_file_atomic(lua_hb_tmp_path, lua_hb_path, string.format("%.3f\n", os.time()))
end

local function check_stop(now)
  local sf = io.open(stop_path, "rb")
  if sf then
    sf:close()
    return "stop_flag", "stop requested by companion"
  end
  if (now - last_hb_check) >= HB_CHECK_INTERVAL then
    last_hb_check = now
    -- Tolerate transient Windows sharing conflicts during atomic os.replace:
    -- only expire after the full wall-clock grace period without an observed advance.
    local hb = read_file(hb_path)
    if hb and #hb > 0 and hb ~= last_hb_value then
      last_hb_value = hb
      last_hb_seen = now
    elseif (now - last_hb_seen) > HB_GRACE_SECONDS then
      return "heartbeat_timeout", string.format("companion heartbeat stale for %.1fs", now - last_hb_seen)
    end
  end
  return nil, nil
end

local function execute_request(req)
  local req_id = req.id or ""
  local code = req.code or ""
  local filename = req.filename
  local chunk_name = (filename and #filename > 0) and ("@" .. filename) or "=<string>"

  local fn, compile_err = load(code, chunk_name, "t", user_env)
  if not fn then
    local err_text = tostring(compile_err)
    return {
      id = req_id,
      status = "error",
      code = "lua_syntax",
      message = first_line(err_text),
      traceback = err_text,
      stdout = "",
    }
  end

  local out_chunks = {}
  local function capture_print(...)
    local n = select("#", ...)
    local parts = {}
    for i = 1, n do
      parts[i] = tostring(select(i, ...))
    end
    out_chunks[#out_chunks + 1] = table.concat(parts, "\t") .. "\n"
  end

  local function capture_console(msg)
    out_chunks[#out_chunks + 1] = tostring(msg)
  end

  local prev_g_print = _G.print
  local prev_env_print = rawget(user_env, "print")
  local orig_console = reaper.ShowConsoleMsg
  local console_hooked = false

  _G.print = capture_print
  rawset(user_env, "print", capture_print)
  if orig_console then
    console_hooked = pcall(function()
      reaper.ShowConsoleMsg = capture_console
    end)
  end

  local ok, run_err = xpcall(fn, debug.traceback)

  _G.print = prev_g_print
  rawset(user_env, "print", prev_env_print)
  if console_hooked then
    pcall(function()
      reaper.ShowConsoleMsg = orig_console
    end)
  end

  local stdout = table.concat(out_chunks)
  if ok then
    return {
      id = req_id,
      status = "ok",
      code = "",
      message = "",
      traceback = "",
      stdout = stdout,
    }
  end

  local trace = tostring(run_err)
  return {
    id = req_id,
    status = "error",
    code = "lua_runtime",
    message = first_line(trace),
    traceback = trace,
    stdout = stdout,
  }
end

local function poll_once()
  if stopped then
    return
  end

  local now = now_precise()
  local stop_reason, stop_detail = check_stop(now)
  if stop_reason then
    mark_stopped(stop_reason, stop_detail)
    return
  end

  write_lua_heartbeat(now)

  local raw = read_file(req_path)
  if raw then
    os.remove(req_path)
    local req = decode_frame(raw)
    local res = execute_request(req)
    write_file_atomic(res_tmp_path, res_path, encode_frame(res))
    -- Pause heartbeat timeout while executing user code: refresh timestamps on completion.
    local finished_at = now_precise()
    last_hb_seen = finished_at
    last_hb_check = finished_at
    local latest_hb = read_file(hb_path)
    if latest_hb and #latest_hb > 0 then
      last_hb_value = latest_hb
    end
    write_lua_heartbeat(finished_at)
  end
end

local function poll()
  local ok, err = pcall(poll_once)
  if not ok then
    mark_stopped("poll_error", tostring(err))
    return
  end
  if not stopped then
    reaper.defer(poll)
  end
end

reaper.defer(poll)
