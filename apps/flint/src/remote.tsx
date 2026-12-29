import {
  Badge,
  Button,
  Callout,
  Code,
  CodeBlock,
  Field,
  FieldLabel,
  Flex,
  Icon,
  List,
  Page,
  PageBar,
  Status,
  Text,
  TextArea,
  TextField,
} from "@cairn/ui";
import { Check, Copy, Link2, Pause, Play, RefreshCw, Unplug, X } from "lucide-react";
import { useState, type ReactNode } from "react";
import {
  cancelPendingInbound,
  createRemoteInvite,
  inspectRemoteInvite,
  joinRemoteSession,
  leaveInboundAssist,
  readInboundActivity,
  revokePeer,
  setInboundAssistPaused,
  type AddressAttempt,
  type DialStage,
  type NetworkAddressKind,
  type PeerSession,
  type PeerState,
  type PeersState,
  type RemoteDiagnosticEvent,
} from "./backend.js";
import { messageOf, useResource } from "./resource.js";
import { ErrorNotice, formatTime, Loading } from "./shared.js";

const peerTone: Readonly<Record<PeerState, "success" | "warning" | "danger" | "neutral">> = {
  pending: "warning",
  connecting: "warning",
  connected: "success",
  paused: "warning",
  offline: "danger",
  closing: "warning",
  ended: "neutral",
};

const peerLabel: Readonly<Record<PeerState, string>> = {
  pending: "Waiting for helper",
  connecting: "Connecting",
  connected: "Connected",
  paused: "Paused",
  offline: "Offline (reconnecting)",
  closing: "Closing",
  ended: "Ended",
};

const addressKindLabel: Readonly<Record<NetworkAddressKind, string>> = {
  lan: "LAN",
  tailscale: "Tailscale",
  virtual: "Virtual",
  loopback: "Loopback",
  unknown: "Other",
};

const stageLabel: Readonly<Record<DialStage, string>> = {
  filter: "filter",
  tcp: "TCP",
  tls: "TLS",
  identity: "identity",
  auth: "auth",
};

const operationLabel: Readonly<Record<string, string>> = {
  dial: "Outbound dial",
  reconnect: "Reconnect",
  inbound_handshake: "Inbound handshake",
};

const endReasonLabel: Readonly<Record<string, string>> = {
  invite_expired: "Invite expired",
  handshake_timeout: "Handshake timed out",
  reconnect_timeout: "Reconnect timed out",
  idle_timeout: "Idle timeout",
  revoked_by_initiator: "Revoked by initiator",
  revoked_by_helper: "Ended by helper",
  closed_by_initiator: "Ended by initiator",
  closed_by_helper: "Ended by helper",
  backend_stopping: "Backend stopped",
};

function formatEndReason(reason: string | null | undefined): string | null {
  if (!reason) return null;
  return endReasonLabel[reason] ?? reason;
}

function AttemptList({ attempts }: Readonly<{ attempts: readonly AddressAttempt[] }>) {
  if (attempts.length === 0) return null;
  return (
    <Flex direction="column" gap="1" minWidth="0">
      {attempts.map((attempt, index) => (
        <Flex key={`${attempt.address}-${index}`} align="center" justify="between" gap="2" wrap="wrap">
          <Flex align="center" gap="2" wrap="wrap" minWidth="0">
            <Code>{attempt.address}</Code>
            <Badge size="sm">{addressKindLabel[attempt.kind]}</Badge>
            <Text size="caption" tone="muted">
              {stageLabel[attempt.stage]} · {attempt.elapsed_ms}ms
            </Text>
          </Flex>
          <Status tone={attempt.ok ? "success" : "danger"}>
            {attempt.ok ? "OK" : (attempt.error_code ?? "failed")}
          </Status>
        </Flex>
      ))}
    </Flex>
  );
}

function DiagnosticRow({ event }: Readonly<{ event: RemoteDiagnosticEvent }>) {
  const title = operationLabel[event.operation] ?? event.operation;
  const meta = [event.remote_address, `${stageLabel[event.stage]} · ${event.elapsed_ms}ms`, formatTime(event.timestamp)]
    .filter(Boolean)
    .join(" · ");
  return (
    <List.Content>
      <Flex direction="column" gap="2" minWidth="0">
        <Flex align="center" justify="between" gap="2" wrap="wrap">
          <Flex align="center" gap="2" wrap="wrap" minWidth="0">
            <Text size="label" weight="medium">
              {title}
            </Text>
            <Status tone={event.ok ? "success" : "danger"}>{event.ok ? "OK" : (event.error_code ?? "failed")}</Status>
          </Flex>
          <Text size="caption" tone="muted">
            {meta}
          </Text>
        </Flex>
        <Text size="caption" tone="muted">
          {event.summary}
        </Text>
        <AttemptList attempts={event.attempts} />
      </Flex>
    </List.Content>
  );
}

function PeerRow({
  session,
  copiedPeerId,
  onCopyInvite,
  children,
}: Readonly<{
  session: PeerSession;
  copiedPeerId?: string | null;
  onCopyInvite?: (peerId: string, invite: string) => void;
  children?: ReactNode;
}>) {
  const name = session.name || session.peer_id;
  const endReason = formatEndReason(session.end_reason);
  const details = [
    session.remote_address || session.peer_id,
    session.capabilities.length > 0 ? session.capabilities.join(", ") : null,
    session.expires_at ? `expires ${formatTime(session.expires_at)}` : null,
    endReason,
  ]
    .filter(Boolean)
    .join(" · ");
  const copied = copiedPeerId === session.peer_id;

  return (
    <List.Content>
      <Flex direction="column" gap="3" minWidth="0">
        <Flex
          direction={{ initial: "column", sm: "row" }}
          align={{ initial: "start", sm: "center" }}
          gap="3"
          justify="between"
        >
          <Flex direction="column" gap="1" minWidth="0" maxWidth="100%">
            <Flex align="center" wrap="wrap" gap="2">
              <Text size="label" weight="medium" truncate title={name}>
                {name}
              </Text>
              <Status tone={peerTone[session.state]}>{peerLabel[session.state]}</Status>
            </Flex>
            <Text size="caption" tone="muted">
              {details}
            </Text>
            {session.last_diagnostic && !session.last_diagnostic.ok ? (
              <Text size="caption" tone="muted">
                {session.last_diagnostic.summary}
              </Text>
            ) : null}
          </Flex>
          {children ? (
            <Flex gap="2" wrap="wrap" flexShrink="0" maxWidth="100%">
              {children}
            </Flex>
          ) : null}
        </Flex>
        {session.invite ? (
          <Flex direction="column" gap="2" minWidth="0">
            <CodeBlock wrap aria-label={`One-time invite for ${name}`}>
              {session.invite}
            </CodeBlock>
            <Flex align="center" gap="3" wrap="wrap">
              {onCopyInvite ? (
                <Button size="sm" variant="secondary" onClick={() => onCopyInvite(session.peer_id, session.invite!)}>
                  <Icon glyph={copied ? Check : Copy} size="sm" />
                  {copied ? "Copied" : "Copy invite"}
                </Button>
              ) : null}
              {session.fingerprint ? (
                <Text size="caption" tone="muted">
                  Fingerprint: {session.fingerprint.slice(0, 16)}…
                </Text>
              ) : null}
            </Flex>
          </Flex>
        ) : null}
      </Flex>
    </List.Content>
  );
}

export function Remote({
  peers,
  loading,
  error,
  peersVersion = 0,
  refresh,
}: Readonly<{
  peers: PeersState | null;
  loading: boolean;
  error: string;
  peersVersion?: number;
  refresh: () => void;
}>) {
  const [inviteName, setInviteName] = useState("");
  const [copiedPeerId, setCopiedPeerId] = useState<string | null>(null);
  const [joinInput, setJoinInput] = useState("");
  const [helperName, setHelperName] = useState("");
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState("");

  const inbound = peers?.inbound ?? null;
  const pendingInbound = peers?.pending_inbound ?? null;
  const outbound = peers?.outbound ?? [];
  const recentEnded = peers?.recent_ended ?? [];
  const diagnostics = peers?.diagnostics ?? [];
  const reachability = peers?.reachability ?? null;
  const activity = useResource(inbound ? "inbound-activity" : null, () => readInboundActivity(50), 0, peersVersion);

  const handleCreateInvite = async () => {
    setActionError("");
    setBusy(true);
    try {
      await createRemoteInvite(inviteName.trim(), null);
      setInviteName("");
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  const handleCopyInvite = async (peerId: string, invite: string) => {
    try {
      await navigator.clipboard.writeText(invite);
      setCopiedPeerId(peerId);
      setTimeout(() => {
        setCopiedPeerId((current) => (current === peerId ? null : current));
      }, 1500);
    } catch (error) {
      setActionError(messageOf(error));
    }
  };

  const handleRevoke = async (peerId: string) => {
    setActionError("");
    setBusy(true);
    try {
      await revokePeer(peerId);
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  const handleInspect = async () => {
    if (!joinInput.trim()) return;
    setActionError("");
    setBusy(true);
    try {
      await inspectRemoteInvite(joinInput.trim());
      setJoinInput("");
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
      refresh();
    } finally {
      setBusy(false);
    }
  };

  const handleConfirmPending = async () => {
    if (!pendingInbound) return;
    setActionError("");
    setBusy(true);
    try {
      await joinRemoteSession("", helperName.trim(), pendingInbound.peer_id, pendingInbound.capabilities);
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
      refresh();
    } finally {
      setBusy(false);
    }
  };

  const handleDismissPending = async () => {
    setActionError("");
    setBusy(true);
    try {
      await cancelPendingInbound();
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  const handleTogglePause = async () => {
    if (!inbound) return;
    setActionError("");
    setBusy(true);
    try {
      await setInboundAssistPaused(inbound.state !== "paused");
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  const handleLeave = async () => {
    setActionError("");
    setBusy(true);
    try {
      await leaveInboundAssist();
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Page.Root width="reading">
      <PageBar.Root>
        <PageBar.Title>Remote</PageBar.Title>
        <PageBar.Action icon={RefreshCw} label="Refresh remote sessions" onSelect={refresh} disabled={loading} />
      </PageBar.Root>
      <Page.Content>
        <ErrorNotice error={error} retry={refresh} />
        <ErrorNotice error={actionError} />
        {!peers && !error ? <Loading>Loading sessions…</Loading> : null}
        {peers ? (
          <>
            <List.Section title="Get assistance">
              {inbound ? (
                <PeerRow session={inbound}>
                  <Button size="sm" variant="secondary" disabled={busy} onClick={() => void handleTogglePause()}>
                    <Icon glyph={inbound.state === "paused" ? Play : Pause} size="sm" />
                    {inbound.state === "paused" ? "Resume" : "Pause"}
                  </Button>
                  <Button size="sm" variant="destructive" disabled={busy} onClick={() => void handleLeave()}>
                    <Icon glyph={Unplug} size="sm" />
                    End session
                  </Button>
                </PeerRow>
              ) : (
                <>
                  {pendingInbound ? (
                    <List.Content>
                      <Callout.Root tone="info">
                        <Callout.Body>
                          <Callout.Title>
                            Allow remote assistance from{" "}
                            {pendingInbound.initiator_name || pendingInbound.selected_address}?
                          </Callout.Title>
                          <Flex direction="column" gap="3" minWidth="0">
                            <List.Section>
                              <List.Item trailing={<Code>{pendingInbound.selected_address}</Code>}>Address</List.Item>
                              <List.Item trailing={pendingInbound.capabilities.join(", ")}>Capabilities</List.Item>
                              <List.Item trailing={formatTime(pendingInbound.expires_at)}>Expires</List.Item>
                              <List.Content>
                                <Field>
                                  <FieldLabel>TLS SPKI fingerprint</FieldLabel>
                                  <TextArea
                                    readOnly
                                    monospaced
                                    value={pendingInbound.fingerprint}
                                    rows={2}
                                    resize="none"
                                  />
                                </Field>
                              </List.Content>
                            </List.Section>
                            <AttemptList attempts={pendingInbound.attempts} />
                            <Flex
                              direction={{ initial: "column", sm: "row" }}
                              align={{ initial: "start", sm: "center" }}
                              gap="2"
                            >
                              <TextField.Root
                                aria-label="Node display name"
                                placeholder="Display name (optional)"
                                disabled={busy}
                                value={helperName}
                                onChange={(event) => setHelperName(event.target.value)}
                              />
                              <Button disabled={busy} onClick={() => void handleConfirmPending()}>
                                Allow session
                              </Button>
                              <Button variant="secondary" disabled={busy} onClick={() => void handleDismissPending()}>
                                <Icon glyph={X} size="sm" />
                                Dismiss
                              </Button>
                            </Flex>
                          </Flex>
                        </Callout.Body>
                      </Callout.Root>
                    </List.Content>
                  ) : null}
                  <List.Content>
                    <Flex direction="column" gap="3">
                      <Field>
                        <FieldLabel>Invite URI</FieldLabel>
                        <TextField.Root
                          placeholder="flint://assist?v=1&p=..."
                          disabled={busy}
                          value={joinInput}
                          onChange={(event) => setJoinInput(event.target.value)}
                          spellCheck={false}
                        />
                      </Field>
                      <Flex
                        direction={{ initial: "column", sm: "row" }}
                        align={{ initial: "start", sm: "center" }}
                        gap="3"
                      >
                        <TextField.Root
                          aria-label="Node display name"
                          placeholder="Display name (optional)"
                          disabled={busy}
                          value={helperName}
                          onChange={(event) => setHelperName(event.target.value)}
                        />
                        <Button disabled={busy || !joinInput.trim()} onClick={() => void handleInspect()}>
                          <Icon glyph={Link2} size="sm" />
                          Review invite
                        </Button>
                      </Flex>
                    </Flex>
                  </List.Content>
                </>
              )}
            </List.Section>

            {inbound ? (
              <List.Section title="Recent activity">
                {activity.error ? (
                  <List.Content>
                    <ErrorNotice error={activity.error} retry={activity.reload} />
                  </List.Content>
                ) : null}
                {activity.loading && !activity.data ? (
                  <List.Content>
                    <Loading>Loading activity…</Loading>
                  </List.Content>
                ) : null}
                {activity.data?.slice(0, 15).map((entry, idx) => (
                  <List.Item
                    key={`${entry.timestamp}-${idx}`}
                    description={`${entry.target} · ${entry.summary} · ${formatTime(entry.timestamp)}`}
                    trailing={<Badge>{entry.outcome}</Badge>}
                  >
                    {entry.action}
                  </List.Item>
                ))}
                {activity.data?.length === 0 && !activity.error ? <List.Item>No activity yet</List.Item> : null}
              </List.Section>
            ) : null}

            <List.Section title="Assist others">
              {outbound.map((session) => (
                <PeerRow
                  key={session.peer_id}
                  session={session}
                  copiedPeerId={copiedPeerId}
                  onCopyInvite={(peerId, invite) => void handleCopyInvite(peerId, invite)}
                >
                  <Button
                    size="sm"
                    variant="secondary"
                    disabled={busy}
                    onClick={() => void handleRevoke(session.peer_id)}
                  >
                    <Icon glyph={Unplug} size="sm" />
                    {session.state === "pending" ? "Cancel" : "Disconnect"}
                  </Button>
                </PeerRow>
              ))}
              <List.Content>
                <Flex direction={{ initial: "column", sm: "row" }} align={{ initial: "start", sm: "center" }} gap="3">
                  <TextField.Root
                    aria-label="Initiator display name"
                    placeholder="Display name (optional)"
                    value={inviteName}
                    onChange={(event) => setInviteName(event.target.value)}
                  />
                  <Button disabled={busy} onClick={() => void handleCreateInvite()}>
                    Create invite
                  </Button>
                </Flex>
              </List.Content>
            </List.Section>

            {recentEnded.length > 0 ? (
              <List.Section title="Recent sessions">
                {recentEnded.slice(0, 10).map((session) => (
                  <PeerRow key={`${session.peer_id}-${session.created_at}`} session={session} />
                ))}
              </List.Section>
            ) : null}

            {diagnostics.length > 0 ? (
              <List.Section title="Diagnostics">
                {diagnostics.slice(0, 10).map((event, idx) => (
                  <DiagnosticRow key={`${event.timestamp}-${event.operation}-${idx}`} event={event} />
                ))}
              </List.Section>
            ) : null}

            {reachability ? (
              <List.Section title="Local reachability">
                <List.Item trailing={<Code>{reachability.port}</Code>}>Listening port</List.Item>
                {reachability.addresses.length > 0 ? (
                  reachability.addresses.map((network) => (
                    <List.Item
                      key={`${network.interface}/${network.address}`}
                      trailing={
                        <Flex align="center" gap="2">
                          <Badge size="sm">{addressKindLabel[network.kind]}</Badge>
                          <Code>{network.address}</Code>
                        </Flex>
                      }
                    >
                      {network.interface || "Network address"}
                    </List.Item>
                  ))
                ) : (
                  <List.Item trailing="None">Network addresses</List.Item>
                )}
              </List.Section>
            ) : null}
          </>
        ) : null}
      </Page.Content>
    </Page.Root>
  );
}
