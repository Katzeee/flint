import assert from "node:assert/strict";
import { test } from "node:test";
import { connectionOf, sessionLostReasonOf } from "../src/connection-status.ts";

test("connectionOf distinguishes ready, connecting, session_lost, and not_connected", () => {
  assert.equal(connectionOf({ registration: null }), "not_connected");
  assert.equal(
    connectionOf({
      registration: {
        name: "REAPER",
        runtime_version: "Lua 5.4",
        bridge_version: "0.1.0",
        execution_ready: true,
        session_state: "ready",
        session_reason: null,
      },
    }),
    "ready",
  );
  assert.equal(
    connectionOf({
      registration: {
        name: "REAPER",
        runtime_version: "Lua 5.4",
        bridge_version: "0.1.0",
        execution_ready: true,
        session_state: "busy",
        session_reason: null,
      },
    }),
    "ready",
  );
  assert.equal(
    connectionOf({
      registration: {
        name: "REAPER",
        runtime_version: "Lua 5.4",
        bridge_version: "0.1.0",
        execution_ready: false,
        session_state: "starting",
        session_reason: null,
      },
    }),
    "connecting",
  );
  const lost = {
    registration: {
      name: "REAPER",
      runtime_version: "Lua 5.4",
      bridge_version: "0.1.0",
      execution_ready: false,
      session_state: "lost",
      session_reason: { code: "reaper_lua_stopped", message: "heartbeat timeout" },
    },
  };
  assert.equal(connectionOf(lost), "session_lost");
  assert.equal(sessionLostReasonOf(lost), "heartbeat timeout");
  assert.equal(
    connectionOf({
      registration: {
        name: "REAPER",
        runtime_version: "Lua 5.4",
        bridge_version: "0.1.0",
        execution_ready: false,
        session_state: "closed",
        session_reason: null,
      },
    }),
    "not_connected",
  );
});
