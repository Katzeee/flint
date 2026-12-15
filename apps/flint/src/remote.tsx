import {
  AlertDialog,
  Badge,
  Button,
  Callout,
  Code,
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
import { Copy, Link2, Pause, Play, RefreshCw, Unplug } from "lucide-react";
import { useState, type ReactNode } from "react";
import {
  createRemoteInvite,
  inspectRemoteInvite,
  joinRemoteSession,
  leaveInboundAssist,
  readInboundActivity,
  revokePeer,
  setInboundAssistPaused,
  type CreateRemoteInviteResponse,
  type InspectRemoteInviteResponse,
  type PeerSession,
  type PeerState,
  type PeersState,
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

function PeerRow({ session, children }: Readonly<{ session: PeerSession; children: ReactNode }>) {
  const name = session.name || session.peer_id;
  const details = [
    session.remote_address || session.peer_id,
    session.capabilities.length > 0 ? session.capabilities.join(", ") : null,
    session.expires_at ? `expires ${formatTime(session.expires_at)}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <List.Content>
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
        </Flex>
        <Flex gap="2" wrap="wrap" flexShrink="0" maxWidth="100%">
          {children}
        </Flex>
      </Flex>
    </List.Content>
  );
}

export function Remote({
  peers,
  loading,
  error,
  refresh,
}: Readonly<{
  peers: PeersState | null;
  loading: boolean;
  error: string;
  refresh: () => void;
}>) {
  const [inviteName, setInviteName] = useState("");
  const [createdInvite, setCreatedInvite] = useState<CreateRemoteInviteResponse | null>(null);
  const [copiedInvite, setCopiedInvite] = useState(false);
  const [joinInput, setJoinInput] = useState("");
  const [helperName, setHelperName] = useState("");
  const [inspected, setInspected] = useState<InspectRemoteInviteResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState("");

  const inbound = peers?.inbound ?? null;
  const outbound = peers?.outbound ?? [];
  const activity = useResource(inbound ? "inbound-activity" : null, () => readInboundActivity(50), 2500);

  const handleCreateInvite = async () => {
    setActionError("");
    setBusy(true);
    try {
      const created = await createRemoteInvite(inviteName.trim(), null);
      setCreatedInvite(created);
      setCopiedInvite(false);
      refresh();
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  const handleCopyInvite = async () => {
    if (!createdInvite) return;
    try {
      await navigator.clipboard.writeText(createdInvite.invite);
      setCopiedInvite(true);
      setTimeout(() => setCopiedInvite(false), 1500);
    } catch (error) {
      setActionError(messageOf(error));
    }
  };

  const handleRevoke = async (peerId: string) => {
    setActionError("");
    setBusy(true);
    try {
      await revokePeer(peerId);
      if (createdInvite?.peer_id === peerId) setCreatedInvite(null);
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
      setInspected(await inspectRemoteInvite(joinInput.trim()));
    } catch (error) {
      setActionError(messageOf(error));
    } finally {
      setBusy(false);
    }
  };

  const handleConfirmJoin = async () => {
    if (!inspected) return;
    setActionError("");
    setBusy(true);
    try {
      await joinRemoteSession(joinInput.trim(), helperName.trim(), inspected.peer_id, inspected.capabilities);
      setInspected(null);
      setJoinInput("");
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
        <PageBar.Title>Remote Assistance</PageBar.Title>
        <PageBar.Action icon={RefreshCw} label="Refresh remote sessions" onSelect={refresh} disabled={loading} />
      </PageBar.Root>
      <Page.Content>
        <ErrorNotice error={error} retry={refresh} />
        <ErrorNotice error={actionError} />
        {!peers && !error ? <Loading>Loading sessions…</Loading> : null}
        {peers ? (
          <>
            <List.Section
              title="Get assistance"
              description={
                inbound
                  ? "Closing Flint leaves this session running until you end it or it times out after 30 minutes of inactivity."
                  : "Paste a one-time LAN invite to verify who will have access. You can review the session before allowing it."
              }
            >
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
                <List.Content>
                  <Flex direction="column" gap="3">
                    <Field>
                      <FieldLabel>Invite URI</FieldLabel>
                      <TextArea
                        monospaced
                        placeholder="flint://assist?v=1&p=..."
                        rows={3}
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
                        placeholder="Optional node name (defaults to hostname)"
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
              )}
            </List.Section>

            {inbound ? (
              <List.Section title="Recent remote activity">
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
                {activity.data?.length === 0 && !activity.error ? (
                  <List.Item description="Remote operations performed by the initiator appear here.">
                    No activity recorded yet
                  </List.Item>
                ) : null}
              </List.Section>
            ) : null}

            <List.Section
              title="Assist others"
              description="Share a one-time invite with a colleague on your LAN. Once they approve access, open Applications to see what’s running on their machine."
            >
              {outbound.map((session) => (
                <PeerRow key={session.peer_id} session={session}>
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
                    placeholder="Your display name (optional)"
                    value={inviteName}
                    onChange={(event) => setInviteName(event.target.value)}
                  />
                  <Button disabled={busy} onClick={() => void handleCreateInvite()}>
                    Create invite
                  </Button>
                </Flex>
              </List.Content>
            </List.Section>

            {createdInvite ? (
              <Callout.Root tone="info">
                <Callout.Body>
                  <Callout.Title>
                    One-time invite created (expires {formatTime(createdInvite.expires_at)})
                  </Callout.Title>
                  <Flex direction="column" gap="2">
                    <Code block aria-label="One-time invite">
                      {createdInvite.invite}
                    </Code>
                    <Flex align="center" gap="3" wrap="wrap">
                      <Button size="sm" variant="secondary" onClick={() => void handleCopyInvite()}>
                        <Icon glyph={Copy} size="sm" />
                        {copiedInvite ? "Copied" : "Copy invite"}
                      </Button>
                      <Text size="label" tone="muted">
                        TLS fingerprint: {createdInvite.fingerprint.slice(0, 16)}…
                      </Text>
                    </Flex>
                  </Flex>
                </Callout.Body>
              </Callout.Root>
            ) : null}
          </>
        ) : null}
      </Page.Content>

      <AlertDialog.Root open={inspected !== null} onOpenChange={(open) => !open && setInspected(null)}>
        <AlertDialog.Content>
          <AlertDialog.Title>Allow remote assistance?</AlertDialog.Title>
          <AlertDialog.Description>
            This authorizes the session once for local DCC discovery, attach, preview, and shell execution. You can
            pause or end it at any time.
          </AlertDialog.Description>
          {inspected ? (
            <AlertDialog.Body>
              <List.Section>
                <List.Item trailing={inspected.initiator_name || inspected.selected_address}>
                  Verified initiator
                </List.Item>
                {inspected.initiator_name ? <List.Item trailing={inspected.selected_address}>Address</List.Item> : null}
                <List.Item trailing={inspected.capabilities.join(", ")}>Capabilities</List.Item>
                <List.Item trailing={formatTime(inspected.expires_at)}>Expires</List.Item>
                <List.Content>
                  <Field>
                    <FieldLabel>TLS SPKI fingerprint</FieldLabel>
                    <TextArea readOnly monospaced value={inspected.fingerprint} rows={3} resize="none" />
                  </Field>
                </List.Content>
              </List.Section>
            </AlertDialog.Body>
          ) : null}
          <AlertDialog.Actions>
            <AlertDialog.Cancel>
              <Button variant="secondary" disabled={busy}>
                Cancel
              </Button>
            </AlertDialog.Cancel>
            <AlertDialog.Action>
              <Button disabled={busy} onClick={() => void handleConfirmJoin()}>
                Allow session
              </Button>
            </AlertDialog.Action>
          </AlertDialog.Actions>
        </AlertDialog.Content>
      </AlertDialog.Root>
    </Page.Root>
  );
}
