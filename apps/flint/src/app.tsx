import {
  AppShell,
  Button,
  CairnTheme,
  EmptyState,
  Flex,
  Heading,
  Icon,
  LegalPage,
  Page,
  PageBar,
  Status,
  type CairnAppearance,
} from "@cairn/ui";
import { tauriDragRegion } from "@cairn/host-tauri";
import { AppWindow, CircleAlert, Globe, Layers, Settings as SettingsGlyph } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Applications } from "./applications.js";
import {
  activateTitleBar,
  onDesktopOpened,
  readPeers,
  readSnapshot,
  startBackend,
  stopBackend,
  type App as Application,
} from "./backend.js";
import { navigate, useRoute } from "./navigation.js";
import { Remote } from "./remote.js";
import { messageOf, useResource } from "./resource.js";
import { Settings } from "./settings.js";
import { Workflows } from "./workflows.js";

function savedAppearance(): CairnAppearance {
  try {
    const value = localStorage.getItem("flint.appearance");
    return value === "light" || value === "dark" ? value : "inherit";
  } catch {
    return "inherit";
  }
}

export function App() {
  const route = useRoute();
  const snapshot = useResource("snapshot", readSnapshot, 1500);
  const [appearance, setAppearance] = useState(savedAppearance);
  const [preferenceError, setPreferenceError] = useState("");
  const [chrome, setChrome] = useState(false);
  const [backendBusy, setBackendBusy] = useState<"start" | "stop" | null>("start");
  const [backendError, setBackendError] = useState("");
  const backendPending = useRef(Promise.resolve());
  const changeBackend = (operation: "start" | "stop") => {
    const pending = backendPending.current.then(async () => {
      setBackendBusy(operation);
      setBackendError("");
      try {
        if (operation === "start") await startBackend();
        else await stopBackend();
      } catch (failure) {
        setBackendError(messageOf(failure));
      } finally {
        setBackendBusy(null);
        snapshot.reload();
      }
    });
    backendPending.current = pending;
    return pending;
  };
  // Opening or reopening the desktop establishes a backend; status polling only observes it.
  useEffect(() => {
    void changeBackend("start");
    return onDesktopOpened(() => void changeBackend("start"));
  }, []);
  useEffect(() => {
    let active = true;
    activateTitleBar().then(
      (mode) => {
        if (active) setChrome(mode === "custom");
      },
      () => {},
    );
    return () => {
      active = false;
    };
  }, []);
  const updateAppearance = (value: CairnAppearance) => {
    setAppearance(value);
    try {
      localStorage.setItem("flint.appearance", value);
      setPreferenceError("");
    } catch (error) {
      setPreferenceError(`Could not save appearance: ${messageOf(error)}`);
    }
  };
  const ready = snapshot.data?.backend?.ready === true && !snapshot.error;
  const peers = useResource(ready ? "peers" : null, readPeers, 2500);
  const activeRemoteCount =
    (peers.data?.inbound ? 1 : 0) + (peers.data?.outbound.filter((p) => p.state !== "ended").length ?? 0);
  const inboundAssist = peers.data?.inbound ?? null;
  const connecting = !ready && (backendBusy !== null || (snapshot.loading && !snapshot.data));
  const unavailable = !ready && !connecting;
  const stoppedMessage = backendError
    ? `Backend operation failed: ${backendError}`
    : "Start it to see applications and workflows.";
  const apps = snapshot.data?.apps ?? [];
  const connectedCount = apps.filter((app) => app.registration).length;
  const showAttached = (attached: Application) =>
    snapshot.mutate((current) => ({
      backend: current?.backend ?? null,
      apps: [attached, ...(current?.apps ?? []).filter((app) => app.instance_id !== attached.instance_id)],
    }));
  return (
    <CairnTheme appearance={appearance}>
      <AppShell.Root scroll="panes" windowChrome={chrome ? tauriDragRegion : undefined}>
        {!chrome ? (
          <AppShell.Header>
            <Flex align="center" gap="3">
              <AppShell.NavigationToggle />
              <Heading size="body-large">Flint</Heading>
            </Flex>
          </AppShell.Header>
        ) : null}
        <AppShell.Navigation collapsible label="Flint navigation">
          <AppShell.NavGroup>
            <AppShell.NavItem active={route.page === "apps"} href="#/apps" icon={AppWindow} badge={connectedCount}>
              Applications
            </AppShell.NavItem>
            <AppShell.NavItem active={route.page === "workflows"} href="#/workflows" icon={Layers}>
              Workflows
            </AppShell.NavItem>
            <AppShell.NavItem
              active={route.page === "remote"}
              href="#/remote"
              icon={Globe}
              badge={activeRemoteCount > 0 ? activeRemoteCount : undefined}
            >
              Remote
            </AppShell.NavItem>
          </AppShell.NavGroup>
          <AppShell.NavFooter>
            <Flex direction="column" gap="2">
              {inboundAssist ? (
                <Status tone={inboundAssist.state === "paused" ? "warning" : "info"}>
                  {inboundAssist.state === "paused"
                    ? `Assist paused (${inboundAssist.name || inboundAssist.peer_id})`
                    : `Assisted by ${inboundAssist.name || inboundAssist.peer_id}`}
                </Status>
              ) : null}
              <Status tone={ready ? "success" : connecting ? "warning" : "danger"}>
                {ready ? "Backend running" : connecting ? "Connecting…" : "Backend not running"}
              </Status>
            </Flex>
          </AppShell.NavFooter>
          <AppShell.NavGroup placement="end">
            <AppShell.NavItem
              active={route.page === "settings" || route.page === "legal"}
              href="#/settings"
              icon={SettingsGlyph}
            >
              Settings
            </AppShell.NavItem>
          </AppShell.NavGroup>
        </AppShell.Navigation>
        <AppShell.Main key={route.page === "apps" ? `apps/${route.id ?? ""}` : route.page}>
          {unavailable && (route.page === "apps" || route.page === "workflows" || route.page === "remote") ? (
            <Page.Root>
              <PageBar.Root>
                <PageBar.Title>
                  {route.page === "apps"
                    ? "Applications"
                    : route.page === "workflows"
                      ? "Workflows"
                      : "Remote Assistance"}
                </PageBar.Title>
              </PageBar.Root>
              <Page.Content>
                <EmptyState role="alert">
                  <EmptyState.Illustration>
                    <Icon glyph={CircleAlert} size="lg" />
                  </EmptyState.Illustration>
                  <EmptyState.Title>
                    {snapshot.error ? "Cannot reach the backend" : "The backend is not running"}
                  </EmptyState.Title>
                  <EmptyState.Description>{snapshot.error || stoppedMessage}</EmptyState.Description>
                  <EmptyState.Actions>
                    {snapshot.error ? (
                      <Button onClick={snapshot.reload}>Try again</Button>
                    ) : (
                      <Button onClick={() => void changeBackend("start")}>Start backend</Button>
                    )}
                  </EmptyState.Actions>
                </EmptyState>
              </Page.Content>
            </Page.Root>
          ) : null}
          {!unavailable && route.page === "apps" ? (
            <Applications
              route={route}
              snapshot={snapshot.data}
              loading={snapshot.loading}
              refresh={snapshot.reload}
              onAttached={showAttached}
            />
          ) : null}
          {!unavailable && route.page === "workflows" ? (
            <Workflows selectedId={route.id} executionId={route.execution} apps={apps} />
          ) : null}
          {!unavailable && route.page === "remote" ? (
            <Remote peers={peers.data} loading={peers.loading} error={peers.error} refresh={peers.reload} />
          ) : null}
          {route.page === "settings" ? (
            <Settings
              appearance={appearance}
              onAppearanceChange={updateAppearance}
              preferenceError={preferenceError}
              backend={ready ? (snapshot.data?.backend ?? null) : null}
              busy={backendBusy}
              error={backendError}
              changeBackend={changeBackend}
            />
          ) : null}
          {route.page === "legal" ? (
            <LegalPage backLabel="Back to settings" onBack={() => navigate("settings")} />
          ) : null}
        </AppShell.Main>
      </AppShell.Root>
    </CairnTheme>
  );
}
