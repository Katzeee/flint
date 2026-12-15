import {
  Badge,
  Box,
  Button,
  Card,
  EmptyState,
  Flex,
  Grid,
  Heading,
  Icon,
  Image,
  List,
  Page,
  PageBar,
  Spinner,
  Status,
  Text,
} from "@cairn/ui";
import { AppWindow, RefreshCw, SquareArrowOutUpRight, Terminal, Zap } from "lucide-react";
import { useState, type ReactNode } from "react";
import { attachApp, focusApp, readWorkflows, type App, type AppInfo, type Snapshot } from "./backend.js";
import { appPath, navigate, workflowPath, type Route } from "./navigation.js";
import { messageOf, useResource } from "./resource.js";
import { ErrorNotice, Loading, workflowSummary } from "./shared.js";
import { loadWindowPreview } from "./window-preview.js";
import { hostNames as generatedHostNames } from "./generated/bindings.js";

const hostNames: Readonly<Record<string, string>> = generatedHostNames;
// eslint-disable-next-line cairn/no-raw-visual-values -- Preview tile minimum width is a Flint layout choice.
const cardColumns = "repeat(auto-fill, minmax(min(100%, 260px), 1fr))";

type Connection = "ready" | "connecting" | "not_connected";

function connectionOf({ registration }: App): Connection {
  if (!registration) return "not_connected";
  return registration.execution_ready ? "ready" : "connecting";
}

const connectionTone = {
  ready: "success",
  connecting: "warning",
  not_connected: "neutral",
} as const;
const remotePreviewReason = "Running on another machine";

function remoteNodeIdOf(app: App | undefined): string | null {
  if (!app?.node_id || app.node_id === "local") return null;
  return app.node_id;
}

function supportsPreview(app: App | undefined): boolean {
  if (!app || app.host === "shell") return false;
  return app.local || Boolean(app.node_id);
}

function previewImage(info: AppInfo | null | undefined) {
  const png = info?.preview?.png;
  return png ? `data:image/png;base64,${png}` : undefined;
}

function useWindowPreview(app: App | undefined, revision = 0) {
  const nodeId = remoteNodeIdOf(app);
  return useResource(
    supportsPreview(app) ? `preview:${nodeId ?? "local"}:${app!.host}:${app!.pid}` : null,
    (signal) => loadWindowPreview(app!.pid, nodeId, signal),
    10000,
    revision,
  );
}

function ApplicationCard({
  app,
  revision,
  onAttached,
  onAttachError,
}: Readonly<{
  app: App;
  revision: number;
  onAttached: (app: App) => void;
  onAttachError: (message: string) => void;
}>) {
  const path = appPath(app.instance_id);
  const preview = useWindowPreview(app, revision);
  const [attaching, setAttaching] = useState(false);
  const hostName = hostNames[app.host] ?? app.host;
  const title = preview.data?.window?.title || app.registration?.name || hostName;
  const connection = connectionOf(app);
  const isShell = app.host === "shell";
  const remoteNodeName = !app.local && app.node_id ? app.node_name || app.node_id : null;
  const attachable = !app.registration && Boolean(app.candidate?.attachable);
  const nodeId = remoteNodeIdOf(app);
  const attach = async () => {
    onAttachError("");
    setAttaching(true);
    try {
      onAttached(await attachApp(app.pid, nodeId));
    } catch (error) {
      onAttachError(messageOf(error));
    } finally {
      setAttaching(false);
    }
  };
  return (
    <Card as="article">
      <Card.Media>
        <Image
          src={previewImage(preview.data)}
          alt=""
          aspectRatio="16/10"
          fit="contain"
          fallback={
            <>
              <Icon glyph={isShell ? Terminal : AppWindow} size="lg" />
              <Text size="label" tone="muted">
                {isShell
                  ? app.registration?.runtime_version || "Built-in system shell"
                  : !supportsPreview(app)
                    ? remotePreviewReason
                    : preview.loading
                      ? "Loading preview"
                      : preview.data?.preview?.unavailable_reason || preview.error || "No preview"}
              </Text>
            </>
          }
        />
      </Card.Media>
      <Flex direction="column" gap="2" minWidth="0">
        <Heading as="h3" size="body-large" truncate title={title}>
          <Card.Link href={`#/${path}`}>{title}</Card.Link>
        </Heading>
        <Flex align="center" justify="between" gap="2" minWidth="0">
          <Status
            tone={connectionTone[connection]}
            title={{ ready: "Ready", connecting: "Connecting", not_connected: "Not connected" }[connection]}
          >
            {connection === "connecting" ? `Connecting · ${hostName}` : `${hostName} · PID ${app.pid}`}
          </Status>
          {remoteNodeName ? (
            <Flex minWidth="0" maxWidth="45%">
              <Badge size="sm" title={remoteNodeName}>
                {remoteNodeName}
              </Badge>
            </Flex>
          ) : attachable ? (
            <Button size="sm" variant="secondary" loading={attaching} onClick={() => void attach()}>
              Attach
            </Button>
          ) : null}
        </Flex>
      </Flex>
    </Card>
  );
}

function ApplicationGroup({
  title,
  count,
  loading,
  children,
}: Readonly<{
  title: string;
  count: number;
  loading: boolean;
  children: ReactNode;
}>) {
  return (
    <Flex as="section" direction="column" gap="3">
      <Flex align="center" gap="3">
        <Heading size="title-small">{title}</Heading>
        <Badge>{count}</Badge>
        {loading ? <Spinner size="sm" aria-label={`Updating ${title.toLowerCase()}`} /> : null}
      </Flex>
      <Grid columns={cardColumns} gap="4">
        {children}
      </Grid>
    </Flex>
  );
}

// One labelled fact in a record's summary, beside its preview.
function Fact({ label, children }: Readonly<{ label: string; children: ReactNode }>) {
  return (
    <Flex direction="column" gap="1" minWidth="0">
      <Text size="label" tone="muted">
        {label}
      </Text>
      <Text wrap="pretty">{children}</Text>
    </Flex>
  );
}

function ApplicationDetail({
  app,
  loading,
  onAttached,
}: Readonly<{
  app?: App;
  loading: boolean;
  onAttached: (app: App) => void;
}>) {
  const preview = useWindowPreview(app);
  const [actionError, setActionError] = useState("");
  const [attaching, setAttaching] = useState(false);
  const registration = app?.registration;
  const connection = app ? connectionOf(app) : "not_connected";
  const connected = Boolean(registration);
  const attachable = !registration && Boolean(app?.candidate?.attachable);
  const nodeId = remoteNodeIdOf(app);
  const focus = async () => {
    if (app === undefined) return;
    setActionError("");
    try {
      await focusApp(app.pid, nodeId);
    } catch (error) {
      setActionError(messageOf(error));
    }
  };
  const attach = async () => {
    if (app === undefined) return;
    setActionError("");
    setAttaching(true);
    try {
      onAttached(await attachApp(app.pid, nodeId));
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setAttaching(false);
    }
  };
  const related = useResource(connected ? "workflows" : null, readWorkflows, 5000);
  const records = related.data?.filter((item) => app && item.instance_ids.includes(app.instance_id)) ?? [];
  const hostWindow = preview.data?.window;
  const application = app ? (hostNames[app.host] ?? app.host) : "Application";
  const name = registration?.name || application;
  const executable = app?.candidate?.executable;
  const remoteNodeLabel = nodeId
    ? app?.node_name && app.node_name !== nodeId
      ? `${app.node_name} (${nodeId})`
      : app?.node_name || nodeId
    : null;
  const hasDetails = connected || Boolean(remoteNodeLabel) || Boolean(executable);
  return (
    <Page.Root>
      <PageBar.Root>
        <PageBar.Back label="Back to applications" onSelect={() => navigate("apps")} />
        <PageBar.Title>{app === undefined ? name : `${name} · PID ${app.pid}`}</PageBar.Title>
        {hostWindow?.title ? <PageBar.Subtitle>{hostWindow.title}</PageBar.Subtitle> : null}
        {supportsPreview(app) ? (
          <PageBar.Action
            icon={RefreshCw}
            label="Refresh preview"
            onSelect={preview.reload}
            disabled={preview.loading}
          />
        ) : null}
        {hostWindow ? (
          <PageBar.Action
            icon={SquareArrowOutUpRight}
            label="Switch to application"
            onSelect={() => void focus()}
            priority="primary"
          />
        ) : null}
      </PageBar.Root>
      <Page.Content>
        {loading && !app ? <Loading /> : null}
        {!loading && !app ? (
          <EmptyState>
            <EmptyState.Title>Application no longer available</EmptyState.Title>
          </EmptyState>
        ) : null}
        {app ? (
          <Flex direction="column" gap="6" minWidth="0">
            <Flex gap="5" wrap="wrap" align="start">
              {/* eslint-disable-next-line cairn/no-raw-visual-values -- Matches the application cards' preview width. */}
              <Box width="280px" maxWidth="100%" flexShrink="0">
                <Image
                  key={app.instance_id}
                  src={previewImage(preview.data)}
                  alt={`Window preview of ${hostWindow?.title || name}`}
                  aspectRatio="16/10"
                  fit="contain"
                  loading="eager"
                  fallback={
                    <>
                      <Icon glyph={app.host === "shell" ? Terminal : AppWindow} size="lg" />
                      <Text size="label" tone="muted">
                        {app.host === "shell"
                          ? registration?.runtime_version || "Built-in system shell"
                          : !supportsPreview(app)
                            ? remotePreviewReason
                            : preview.loading
                              ? "Loading preview"
                              : preview.data?.preview?.unavailable_reason || "No preview"}
                      </Text>
                    </>
                  }
                />
              </Box>
              {/* eslint-disable-next-line cairn/no-raw-visual-values -- Below this width the summary moves under the preview. */}
              <Flex direction="column" gap="4" flexGrow="1" flexBasis="320px" minWidth="0" pt="1">
                <Grid columns="2" gapX="6" gapY="4">
                  <Fact label="Bridge">
                    <Status tone={connectionTone[connection]}>
                      {
                        {
                          ready: "Ready to execute",
                          connecting: "Connecting",
                          not_connected: "Not connected",
                        }[connection]
                      }
                    </Status>
                  </Fact>
                  <Fact label="Application">{application}</Fact>
                  {registration ? (
                    <>
                      <Fact label="Runtime">{registration.runtime_version || "—"}</Fact>
                      <Fact label="Bridge version">{registration.bridge_version}</Fact>
                    </>
                  ) : null}
                </Grid>
                {connected ? null : attachable ? (
                  <Flex align="start">
                    <Button onClick={() => void attach()} disabled={attaching}>
                      {attaching ? <Spinner size="sm" /> : <Icon glyph={Zap} size="sm" />}
                      {attaching ? "Attaching…" : "Attach Bridge"}
                    </Button>
                  </Flex>
                ) : (
                  <Text as="p" size="label" tone="muted">
                    Load the Bridge inside {application}.
                  </Text>
                )}
              </Flex>
            </Flex>
            <ErrorNotice error={preview.error} retry={preview.reload} />
            <ErrorNotice error={actionError} />

            {hasDetails ? (
              <List.Section title="Details">
                {connected ? <List.Item trailing={app.instance_id}>Instance ID</List.Item> : null}
                {remoteNodeLabel ? <List.Item trailing={remoteNodeLabel}>Node</List.Item> : null}
                {executable ? <List.Item description={executable}>Executable</List.Item> : null}
              </List.Section>
            ) : null}

            {connected && (records.length > 0 || related.error) ? (
              <Flex direction="column" gap="3" minWidth="0">
                {records.length > 0 ? (
                  <List.Section title="Workflows">
                    {records.map((record) => (
                      <List.Item
                        key={record.workflow_id}
                        href={`#/${workflowPath(record.workflow_id)}`}
                        description={workflowSummary(record)}
                      >
                        {record.name || "Untitled workflow"}
                      </List.Item>
                    ))}
                  </List.Section>
                ) : null}
                <ErrorNotice error={related.error} retry={related.reload} />
              </Flex>
            ) : null}
          </Flex>
        ) : null}
      </Page.Content>
    </Page.Root>
  );
}

export function Applications({
  route,
  snapshot,
  loading,
  refresh,
  onAttached,
}: Readonly<{
  route: Route;
  snapshot: Snapshot | null;
  loading: boolean;
  refresh: () => void;
  onAttached: (app: App) => void;
}>) {
  const [previewRevision, setPreviewRevision] = useState(0);
  const [attachError, setAttachError] = useState("");
  const apps = snapshot?.apps ?? [];
  const connected = apps.filter((app) => app.registration);
  const available = apps.filter((app) => !app.registration);
  const reload = () => {
    setPreviewRevision((value) => value + 1);
    refresh();
  };
  if (route.id) {
    return (
      <ApplicationDetail
        key={route.id}
        app={apps.find((app) => app.instance_id === route.id)}
        loading={loading}
        onAttached={onAttached}
      />
    );
  }
  const firstLoad = snapshot === null;
  const pageEmpty = apps.length === 0;
  return (
    <Page.Root>
      <PageBar.Root>
        <PageBar.Title>Applications</PageBar.Title>
        <PageBar.Action icon={RefreshCw} label="Refresh applications" onSelect={reload} disabled={loading} />
      </PageBar.Root>
      <Page.Content>
        <ErrorNotice error={attachError} />
        {pageEmpty ? (
          <EmptyState role="status">
            <EmptyState.Illustration>
              {firstLoad ? <Spinner size="sm" /> : <Icon glyph={AppWindow} size="lg" />}
            </EmptyState.Illustration>
            <EmptyState.Title>{firstLoad ? "Looking for applications…" : "No applications running"}</EmptyState.Title>
          </EmptyState>
        ) : (
          <>
            {connected.length > 0 ? (
              <ApplicationGroup title="Connected" count={connected.length} loading={loading}>
                {connected.map((app) => (
                  <ApplicationCard
                    key={app.instance_id}
                    app={app}
                    revision={previewRevision}
                    onAttached={onAttached}
                    onAttachError={setAttachError}
                  />
                ))}
              </ApplicationGroup>
            ) : null}
            {available.length > 0 ? (
              <ApplicationGroup title="Available" count={available.length} loading={loading}>
                {available.map((app) => (
                  <ApplicationCard
                    key={app.instance_id}
                    app={app}
                    revision={previewRevision}
                    onAttached={onAttached}
                    onAttachError={setAttachError}
                  />
                ))}
              </ApplicationGroup>
            ) : null}
          </>
        )}
      </Page.Content>
    </Page.Root>
  );
}
