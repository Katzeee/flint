import assert from "node:assert/strict";
import { test } from "node:test";
import { ResourceCache } from "../src/resource-cache.ts";

test(
  "returning to an in-flight native read reuses its work after the previous page leaves",
  { timeout: 2000 },
  async () => {
    const cache = new ResourceCache();
    let reads = 0;
    const started = Promise.withResolvers();
    const result = Promise.withResolvers();
    const read = (abort) => {
      reads += 1;
      started.resolve(abort);
      return result.promise;
    };
    const first = cache.acquire("preview:blender:1");
    const pending = cache.read(first, read);
    const signal = await started.promise;
    cache.release(first);
    assert.equal(signal.aborted, true);
    const second = cache.acquire("preview:blender:1");
    const reused = cache.read(second, read);
    result.resolve("image");
    assert.equal(await pending, "image");
    assert.equal(await reused, "image");
    assert.equal(reads, 1);
    cache.release(second);
    assert.equal(cache.peek("preview:blender:1").data, "image");
  },
);

test("leaving before a read starts cancels it, and a later visit can read normally", { timeout: 2000 }, async () => {
  const cache = new ResourceCache();
  let reads = 0;
  const read = async () => {
    reads += 1;
    return "result";
  };
  const entry = cache.acquire("workflows");
  const pending = cache.read(entry, read);
  cache.release(entry);
  await assert.rejects(pending, { name: "AbortError" });
  assert.equal(reads, 0);
  const returned = cache.acquire("workflows");
  assert.equal(await cache.read(returned, read), "result");
  assert.equal(reads, 1);
  cache.release(returned);
});

test(
  "a shared read stops only after its last consumer leaves and preserves its last successful value",
  { timeout: 2000 },
  async () => {
    const cache = new ResourceCache();
    const first = cache.acquire("workflows");
    await cache.read(first, async () => "previous");
    const second = cache.acquire("workflows");
    const started = Promise.withResolvers();
    const pending = cache.read(first, (abort) => {
      started.resolve(abort);
      return new Promise((_, reject) => {
        abort.addEventListener("abort", () => reject(abort.reason), { once: true });
      });
    });
    const cancelled = assert.rejects(pending, { name: "AbortError" });
    const signal = await started.promise;
    cache.release(first);
    assert.equal(signal.aborted, false);
    cache.release(second);
    await cancelled;
    assert.equal(cache.peek("workflows").data, "previous");
  },
);

test("a write outlives a read that started before it, and later reads start fresh", { timeout: 2000 }, async () => {
  const cache = new ResourceCache();
  const entry = cache.acquire("snapshot");
  const stale = Promise.withResolvers();
  const pending = cache.read(entry, () => stale.promise);
  cache.write(entry, () => "attached");
  let reads = 0;
  const fresh = Promise.withResolvers();
  const next = cache.read(entry, () => {
    reads += 1;
    return fresh.promise;
  });
  stale.resolve("before attach");
  assert.equal(await pending, "attached");
  assert.equal(entry.data, "attached");
  fresh.resolve("after attach");
  assert.equal(await next, "after attach");
  assert.equal(reads, 1);
  cache.release(entry);
});

test("cache eviction removes inactive results without duplicating active requests", { timeout: 2000 }, async () => {
  const cache = new ResourceCache(2);
  let finish;
  const active = cache.acquire("active");
  const request = cache.read(
    active,
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  for (const key of ["older", "newer"]) {
    const entry = cache.acquire(key);
    await cache.read(entry, async () => key);
    cache.release(entry);
  }
  assert.equal(cache.peek("older"), undefined);
  assert.equal(cache.peek("newer").data, "newer");
  const second = cache.acquire("active");
  const shared = cache.read(second, () => {
    throw new Error("Duplicate native read");
  });
  finish("completed");
  assert.equal(await request, "completed");
  assert.equal(await shared, "completed");
  cache.release(active);
  cache.release(second);
});

test("topic invalidation marks unmounted entries stale and notifies active subscribers", async () => {
  const cache = new ResourceCache();
  const entry = cache.acquire("workflows", "workflows");
  await cache.read(entry, async () => "v1");
  cache.release(entry);
  assert.ok(entry.updatedAt > 0);

  let peerSignals = 0;
  let workflowSignals = 0;
  const stopPeers = cache.subscribe("peers", () => {
    peerSignals += 1;
  });
  const stopWorkflows = cache.subscribe("workflows", () => {
    workflowSignals += 1;
  });

  cache.invalidateTopics(["workflows"]);
  assert.equal(entry.updatedAt, 0);
  assert.equal(workflowSignals, 1);
  assert.equal(peerSignals, 0);

  cache.invalidateTopics(["all"]);
  assert.equal(workflowSignals, 2);
  assert.equal(peerSignals, 1);
  stopPeers();
  stopWorkflows();
});
