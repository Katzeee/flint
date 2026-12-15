import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { test } from "node:test";
import { _electron } from "playwright-core";
import { preview } from "vite";
import { build } from "esbuild";

const appRoot = dirname(dirname(fileURLToPath(import.meta.url)));

// Exercise the generated bindings through Tauri's SDK transport mock.
const ipcMock = await build({
  stdin: {
    contents: `
      import { mockIPC } from "@tauri-apps/api/mocks";
      import { emit } from "@tauri-apps/api/event";
      mockIPC((command, args) => window.__mockInvoke(command, args), { shouldMockEvents: true });
      window.__emitEvent = emit;
    `,
    resolveDir: appRoot,
  },
  bundle: true,
  write: false,
  format: "iife",
});

async function withDesktop(run) {
  // Serve the window's own content security policy, so the view loads under the rules Tauri applies.
  const tauri = JSON.parse(await readFile(join(appRoot, "src-tauri/tauri.conf.json"), "utf8"));
  const server = await preview({
    preview: {
      host: "127.0.0.1",
      port: 0,
      headers: { "Content-Security-Policy": tauri.app.security.csp },
    },
  });
  let application;
  try {
    const address = server.httpServer.address();
    assert.ok(address && typeof address !== "string");
    application = await _electron.launch({
      args: [join(appRoot, "tests/harness.cjs")],
      cwd: appRoot,
    });
    const page = await application.firstWindow();
    await page.setViewportSize({ width: 1280, height: 850 });
    await page.addInitScript({ content: ipcMock.outputFiles[0].text });
    const cspViolations = [];
    await page.exposeFunction("__recordCspViolation", (violation) => {
      cspViolations.push(violation);
    });
    await page.addInitScript(() => {
      window.__cspReports = [];
      document.addEventListener("securitypolicyviolation", (event) =>
        window.__cspReports.push(
          window.__recordCspViolation({
            document: document.URL,
            directive: event.effectiveDirective,
            resource: event.blockedURI,
          }),
        ),
      );
    });
    await run(page, `http://127.0.0.1:${address.port}/`);
    await page.evaluate(() => Promise.all(window.__cspReports));
    assert.deepEqual(cspViolations, []);
  } finally {
    try {
      await application?.close();
    } finally {
      await new Promise((resolve, reject) => server.httpServer.close((error) => (error ? reject(error) : resolve())));
    }
  }
}

test("desktop navigation preserves connection identity and asynchronous selection", async () => {
  await withDesktop(async (page, url) => {
    await page.addInitScript(() => {
      window.__invokeCalls = [];
      window.__mayaApp = {
        instance_id: "maya-1",
        host: "maya",
        pid: 4520,
        local: true,
        registration: null,
        candidate: { executable: "C:/Maya/maya.exe", attachable: true },
      };
      window.__mockSnapshot = {
        backend: {
          ready: true,
          pid: 4312,
          bridge_addresses: [{ interface: "", address: "127.0.0.1" }],
          bridge_port: 6321,
        },
        apps: [window.__mayaApp],
      };
      const summary = (id, name) => ({
        workflow_id: id,
        name,
        description: "",
        execution_count: 1,
        instance_ids: ["maya-1"],
        running_count: 0,
        failed_count: 0,
        updated_at: "2026-09-29T10:00:00Z",
      });
      window.__workflows = [summary("first", "Asset check"), summary("second", "Material check")];
      const record = (id, name) => ({
        workflow_id: id,
        name,
        description: id === "second" ? "Unbroken_" + "segment_".repeat(30) : "",
        created_at: "2026-09-29T10:00:00Z",
        execs: [
          {
            execution_id: "0001",
            name: "Inspect scene",
            instance_id: "maya-1",
            code: `print('${name}')`,
            status: "succeeded",
            stdout: name,
            stderr: "",
            error: id === "second" ? { code: "failed", message: "Error_" + "path_".repeat(30) } : null,
            traceback: null,
            started_at: "2026-09-29T10:00:00Z",
            finished_at: "2026-09-29T10:00:01Z",
          },
        ],
      });
      window.__mockInvoke = async (command, args) => {
        window.__invokeCalls.push({ command, args });
        if (command === "activate_title_bar") return "custom";
        if (command === "snapshot") {
          const current = structuredClone(window.__mockSnapshot);
          if (!window.__holdSnapshot) return current;
          return new Promise((resolve) => {
            window.__releaseSnapshot = () => resolve(current);
          });
        }
        if (command === "workflows") return structuredClone(window.__workflows);
        if (command === "workflow") {
          if (args.id === "first" && window.__delayFirst)
            return new Promise((resolve) => {
              window.__finishFirst = () => resolve(record("first", "Asset check"));
            });
          return record(args.id, args.id === "first" ? "Asset check" : "Material check");
        }
        if (command === "app_info") {
          if (args.preview !== true) throw new Error("Application cards must request previews explicitly");
          window.__captures = (window.__captures ?? 0) + 1;
          window.__peakCaptures = Math.max(window.__peakCaptures ?? 0, window.__captures);
          if (window.__captures > 2) {
            window.__captures -= 1;
            throw new Error("Window previews are busy");
          }
          await new Promise((resolve) => setTimeout(resolve, 80));
          window.__captures -= 1;
          if (args.pid === 4522)
            return {
              app: { ...window.__mayaApp, pid: args.pid },
              window: { title: "Scene maya-3", minimized: true },
              preview: { unavailable_reason: "Window is minimized" },
            };
          const canvas = document.createElement("canvas");
          canvas.width = 640;
          canvas.height = 400;
          const context = canvas.getContext("2d");
          context.fillStyle = "#78988b";
          context.fillRect(0, 0, canvas.width, canvas.height);
          return {
            app: { ...window.__mayaApp, pid: args.pid },
            window: {
              minimized: false,
              title: args.pid === 4520 ? "Character_Rig.ma" : `Scene maya-${args.pid - 4519}`,
            },
            preview: { png: canvas.toDataURL("image/png").split(",")[1] },
          };
        }
        if (command === "focus_app") return;
        if (command === "attach") {
          const attached = {
            ...window.__mayaApp,
            registration: {
              name: "Maya session",
              runtime_version: "Python 3.11",
              bridge_version: "0.1.0",
              execution_ready: true,
            },
          };
          window.__mockSnapshot.apps = [attached];
          return attached;
        }
        if (command === "desktop_info")
          return {
            version: "0.1.0",
            state_dir: "C:/FlintData",
          };
        if (command === "start_backend") return window.__mockSnapshot.backend;
        if (command === "list_peers") return { outbound: [], inbound: null, recent_ended: [] };
        throw new Error(`Unexpected command: ${command}`);
      };
    });
    await page.goto(url);
    await page.getByRole("heading", { name: "Available", exact: true }).waitFor();
    assert.equal(await page.getByRole("heading", { name: "Connected", exact: true }).count(), 0);
    await page.getByRole("article").getByRole("link").click();
    await page.getByText("C:/Maya/maya.exe", { exact: true }).waitFor();

    // A status poll already in flight when attach succeeds still reports the process as not connected.
    // The attached application must not fall back to that answer, not even for one render.
    await page.evaluate(() => {
      window.__holdSnapshot = true;
    });
    await page.waitForFunction(() => typeof window.__releaseSnapshot === "function");
    await page.getByRole("button", { name: "Attach Bridge", exact: true }).click();
    await page.getByText("Ready to execute", { exact: true }).waitFor();
    assert.deepEqual(await page.evaluate(() => window.__invokeCalls.find((call) => call.command === "attach").args), {
      pid: 4520,
      nodeId: null,
    });
    const pollsBeforeRelease = await page.evaluate(() => {
      window.__attachReappeared = false;
      new MutationObserver(() => {
        if (
          [...document.querySelectorAll("button")].some(
            (button) => button.textContent === "Attach Bridge" || button.ariaLabel === "Attach Bridge",
          )
        )
          window.__attachReappeared = true;
      }).observe(document.body, { childList: true, subtree: true, characterData: true });
      window.__holdSnapshot = false;
      window.__releaseSnapshot();
      return window.__invokeCalls.filter((call) => call.command === "snapshot").length;
    });
    await page.waitForFunction(
      (count) => window.__invokeCalls.filter((call) => call.command === "snapshot").length > count,
      pollsBeforeRelease,
    );
    assert.equal(await page.evaluate(() => window.__attachReappeared), false);

    // The same process must not remain in both sections, and its window operations retain its identity.
    await page.getByRole("button", { name: "Switch to application", exact: true }).click();
    await page.waitForFunction(() => {
      const image = document.querySelector('img[alt="Window preview of Character_Rig.ma"]');
      return image?.complete && image.naturalWidth === 640;
    });
    assert.ok(
      await page.evaluate(() =>
        window.__invokeCalls.some((call) => call.command === "focus_app" && call.args.pid === 4520),
      ),
    );
    await page.getByRole("button", { name: "Back to applications" }).click();
    await page.getByRole("link", { name: "Character_Rig.ma", exact: true }).waitFor();
    assert.equal(await page.getByRole("link", { name: "Maya", exact: true }).count(), 0);
    // The thumbnail belongs to the card's navigation target, not just its text link.
    const card = page.getByRole("article").filter({
      has: page.getByRole("link", { name: "Character_Rig.ma", exact: true }),
    });
    const thumbnail = card.locator("img");
    await thumbnail.waitFor({ state: "visible" });
    await thumbnail.scrollIntoViewIfNeeded();
    const imageBounds = await thumbnail.boundingBox();
    assert.ok(imageBounds);
    // The card's stretched link receives the pointer over the image.
    await page.mouse.click(imageBounds.x + imageBounds.width / 2, imageBounds.y + imageBounds.height / 2);
    await page.getByRole("button", { name: "Switch to application", exact: true }).waitFor();
    assert.equal(new URL(page.url()).hash, "#/apps/maya-1");

    // More cards than capture slots must all receive previews without flooding native workers.
    // A remote application sharing a local PID must not borrow that local window.
    await page.evaluate(() => {
      const app = window.__mockSnapshot.apps[0];
      window.__mockSnapshot.apps.push(
        { ...app, instance_id: "custom-2", host: "custom-editor", pid: 4521 },
        { ...app, instance_id: "maya-3", pid: 4522 },
        {
          ...app,
          instance_id: "remote-1",
          local: false,
          registration: { ...app.registration, name: "Remote Maya" },
          candidate: null,
        },
        {
          ...app,
          instance_id: "remote-shell",
          host: "shell",
          local: false,
          node_id: "studio",
          node_name: "production-animation-workstation-12345",
          registration: { ...app.registration, name: "Remote shell", runtime_version: "" },
          candidate: null,
        },
      );
    });
    await page.getByRole("button", { name: "Back to applications" }).click();
    await page.getByRole("link", { name: "Scene maya-2", exact: true }).waitFor();
    await page.getByRole("link", { name: "Scene maya-3", exact: true }).waitFor();
    const customCard = page.getByRole("article").filter({
      has: page.getByRole("link", { name: "Scene maya-2", exact: true }),
    });
    await customCard.locator("img").evaluate((image) => image.decode());
    assert.ok(await page.evaluate(() => window.__peakCaptures <= 2));
    await page
      .getByRole("article")
      .filter({
        has: page.getByRole("link", { name: "Scene maya-3", exact: true }),
      })
      .getByText("Window is minimized", { exact: true })
      .waitFor();
    await page
      .getByRole("article")
      .filter({ has: page.getByRole("link", { name: "Remote Maya", exact: true }) })
      .getByText("Running on another machine", { exact: true })
      .waitFor();

    // A long node label must fit the card and leave its title readable.
    const shell = page.getByRole("article").filter({ hasText: "production-animation-workstation-12345" });
    assert.ok(await shell.evaluate((card) => card.scrollWidth <= card.clientWidth));
    const shellTitle = shell.getByRole("heading", { name: "Remote shell" });
    assert.ok(await shellTitle.evaluate((title) => title.clientWidth >= title.scrollWidth && title.clientWidth > 0));

    // Opening a lower card starts at the top of its detail page, even after scrolling the list.
    await page.setViewportSize({ width: 390, height: 640 });
    await shell.scrollIntoViewIfNeeded();
    await shellTitle.getByRole("link").click();
    await page.getByRole("button", { name: "Back to applications" }).waitFor();
    const preview = await page.getByText("Built-in system shell", { exact: true }).boundingBox();
    assert.ok(preview && preview.y > 0 && preview.y < page.viewportSize().height);
    await page.setViewportSize({ width: 1280, height: 850 });

    await page.getByRole("link", { name: "Workflows", exact: true }).click();
    await page.evaluate(() => {
      window.__delayFirst = true;
    });
    await page.getByRole("button", { name: /Asset check.*1 execution ·/ }).click();
    await page.waitForFunction(() => typeof window.__finishFirst === "function");
    await page.getByRole("button", { name: /Material check/ }).click();
    await page.getByRole("heading", { name: "Material check", exact: true }).waitFor();
    assert.ok(
      await page.evaluate(() => {
        const viewport = document.querySelector(".cairn-ListDetailDetail .cairn-ScrollRegionViewport");
        return viewport !== null && viewport.scrollWidth <= viewport.clientWidth;
      }),
      "workflow detail pane must not overflow horizontally on long unbroken descriptions",
    );
    await page.evaluate(() => {
      window.__finishFirst();
    });
    await page.getByRole("link", { name: /Inspect scene/ }).click();
    assert.equal(new URL(page.url()).hash, "#/workflows/second/executions/0001");
    assert.equal(await page.getByLabel("Output", { exact: true }).textContent(), "Material check");
    assert.equal(await page.getByLabel("Code", { exact: true }).textContent(), "print('Material check')");
    assert.ok(
      await page.evaluate(() => {
        const viewport = document.querySelector(".cairn-ListDetailDetail .cairn-ScrollRegionViewport");
        return viewport !== null && viewport.scrollWidth <= viewport.clientWidth;
      }),
      "execution detail pane must not overflow horizontally on long unbroken errors",
    );

    await page.setViewportSize({ width: 500, height: 750 });
    await page.getByRole("button", { name: "Back to workflow", exact: true }).click();
    await page.getByRole("link", { name: /Inspect scene/ }).waitFor();
    await page.getByRole("button", { name: "Back to Workflows", exact: true }).click();
    await page.getByRole("button", { name: /Material check/ }).waitFor();
    assert.equal(new URL(page.url()).hash, "#/workflows");
  });
});

test("remote sessions distinguish failed reads from empty results and keep controls accessible in narrow windows", async () => {
  await withDesktop(async (page, url) => {
    await page.setViewportSize({ width: 390, height: 740 });
    await page.addInitScript(() => {
      const backend = { ready: true, bridge_addresses: [] };
      const peer = { peer_id: "studio", name: "Studio", state: "connected", capabilities: ["apps", "shell"] };
      window.__mockInvoke = async (command) => {
        if (command === "activate_title_bar") return "custom";
        if (command === "start_backend") return backend;
        if (command === "snapshot") return { backend, apps: [] };
        if (command === "list_peers") {
          if (!window.__canReadPeers) throw new Error("Could not read sessions");
          return {
            inbound: window.__left ? null : peer,
            outbound: [{ ...peer, peer_id: "other", name: "Remote workstation", state: "offline" }],
            recent_ended: [],
          };
        }
        if (command === "inbound_activity") throw new Error("Could not read activity");
        if (command === "leave_inbound_assist") {
          window.__left = true;
          return;
        }
        if (command === "inspect_remote_invite")
          return {
            peer_id: "studio",
            initiator_name: "Studio",
            selected_address: "192.0.2.2:6311",
            capabilities: peer.capabilities,
            expires_at: "2026-12-15T10:00:00Z",
            fingerprint: "ab".repeat(32),
          };
        throw new Error(`Unexpected command: ${command}`);
      };
    });
    await page.goto(`${url}#/remote`);
    await page.getByRole("alert").getByText("Could not read sessions").waitFor();
    assert.equal(await page.getByRole("button", { name: "Create invite" }).count(), 0);
    await page.evaluate(() => {
      window.__canReadPeers = true;
    });
    await page.getByRole("button", { name: "Try again" }).click();
    await page.getByRole("alert").getByText("Could not read activity").waitFor();
    assert.equal(await page.getByText("No activity yet").count(), 0);
    const offline = page.getByText("Offline (reconnecting)", { exact: true });
    assert.ok(await offline.evaluate((label) => label.scrollWidth <= label.clientWidth));
    const end = page.getByRole("button", { name: "End session" });
    const bounds = await end.boundingBox();
    assert.ok(bounds && bounds.x >= 0 && bounds.x + bounds.width <= page.viewportSize().width);
    await end.click();
    await page.getByRole("textbox", { name: "Invite URI" }).fill("flint://assist?v=1&p=example");
    await page.getByRole("button", { name: "Review invite" }).click();
    const dialog = page.getByRole("alertdialog");
    const fingerprint = dialog.getByRole("textbox", { name: "TLS SPKI fingerprint" });
    assert.equal(await fingerprint.inputValue(), "ab".repeat(32));
    assert.ok(await dialog.evaluate((element) => element.scrollWidth <= element.clientWidth));
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await dialog.waitFor({ state: "hidden" });
  });
});

test("backend controls recover from refusal and preserve pending work across navigation and reopening", async () => {
  await withDesktop(async (page, url) => {
    await page.addInitScript(() => {
      window.__invokeCalls = [];
      window.__startDuringStop = [];
      window.__failStart = true;
      let stopping = false;
      const backend = {
        ready: true,
        pid: 4312,
        bridge_addresses: [{ interface: "Ethernet", address: "192.168.1.20" }],
        bridge_port: 6321,
      };
      window.__mockSnapshot = { backend: null, apps: [] };
      window.__mockInvoke = async (command, args) => {
        window.__invokeCalls.push({ command, args });
        if (command === "activate_title_bar") return "custom";
        if (command === "snapshot") return structuredClone(window.__mockSnapshot);
        if (command === "candidates") return [];
        if (command === "list_peers") return { outbound: [], inbound: null, recent_ended: [] };
        if (command === "desktop_info")
          return {
            version: "0.1.0",
            state_dir: "C:/FlintData",
          };
        if (command === "stop_backend") {
          if (!window.__allowStop) throw { code: "backend_busy", message: "executions are still active" };
          if (!window.__holdStop) {
            window.__mockSnapshot = { backend: null, apps: [] };
            return { stopped_pid: backend.pid };
          }
          stopping = true;
          return new Promise((resolve) => {
            window.__finishStop = () => {
              stopping = false;
              window.__mockSnapshot = { backend: null, apps: [] };
              resolve({ stopped_pid: backend.pid });
            };
          });
        }
        if (command === "start_backend") {
          window.__startDuringStop.push(stopping);
          if (window.__failStart) throw { code: "backend_failed", message: "Cannot bind control endpoint" };
          window.__mockSnapshot = { backend, apps: [] };
          return backend;
        }
        throw new Error(`Unexpected command: ${command}`);
      };
    });
    await page.goto(`${url}#/apps`);
    await page.getByText(/Cannot bind control endpoint/).waitFor({ timeout: 5000 });
    await page.evaluate(() => {
      window.__failStart = false;
    });
    await page.getByRole("button", { name: "Start backend", exact: true }).click();
    await page.getByText("No applications running", { exact: true }).waitFor();
    await page.getByRole("link", { name: "Settings", exact: true }).click();

    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Stop backend", exact: true }).click();
    await page.getByText("executions are still active", { exact: true }).waitFor();
    await page.getByRole("alertdialog").waitFor({ state: "hidden" });
    await page.evaluate(() => {
      window.__allowStop = true;
    });
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Stop backend", exact: true }).click();
    assert.equal(
      await page.evaluate(() => window.__invokeCalls.filter((call) => call.command === "stop_backend").length),
      2,
    );
    const backendSection = page.getByRole("region", { name: "Backend" });
    await backendSection.getByText("Stopped", { exact: true }).waitFor();
    await backendSection.getByRole("button", { name: "Start", exact: true }).click();
    await backendSection.getByText("Running", { exact: true }).waitFor();
    await page.evaluate(() => {
      window.__holdStop = true;
    });
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await page.getByRole("alertdialog").getByRole("button", { name: "Stop backend", exact: true }).click();
    await page.waitForFunction(() => typeof window.__finishStop === "function");
    assert.equal(await page.getByRole("button", { name: "Stop", exact: true }).isDisabled(), true);
    await page.getByRole("link", { name: "Applications", exact: true }).click();
    await page.getByText("No applications running", { exact: true }).waitFor();
    await page.getByRole("link", { name: "Settings", exact: true }).click();
    assert.equal(await page.getByRole("button", { name: "Stop", exact: true }).isDisabled(), true);
    // Reopening while stop is pending must establish the backend after that operation.
    await page.evaluate(() => window.__emitEvent("desktop-opened", null));
    await page.evaluate(() => window.__finishStop());
    await page.waitForFunction(
      () => window.__invokeCalls.filter((call) => call.command === "start_backend").length === 4,
    );
    assert.deepEqual(
      await page.evaluate(() => window.__startDuringStop),
      [false, false, false, false],
      "opening, starting, and reopening must not overlap a pending stop",
    );
    await page.getByRole("button", { name: "Stop", exact: true }).and(page.locator(":enabled")).waitFor();
    assert.equal(
      await page.evaluate(() => window.__invokeCalls.filter((call) => call.command === "stop_backend").length),
      3,
    );
    await page.getByRole("link", { name: "Applications", exact: true }).click();
    await page.getByText("No applications running", { exact: true }).waitFor();
  });
});
