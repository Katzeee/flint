import {
  AlertDialog,
  Badge,
  Button,
  Callout,
  Code,
  EmptyState,
  Flex,
  List,
  Page,
  PageBar,
  Section,
  Status,
  Text,
  TextArea,
  TextField,
} from "@cairn/ui";
import { Copy, Link2, Pause, Play, RefreshCw, ShieldAlert, Unplug } from "lucide-react";
import { useState } from "react";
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
import { ErrorNotice, formatTime } from "./shared.js";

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

function PeerRow({
  session,
  busy,
  onRevoke,
}: Readonly<{
  session: PeerSession;
  busy: boolean;
  onRevoke: (peerId: string) => void;
}>) {
  const details = [
    session.remote_address || session.peer_id,
    session.capabilities.length > 0 ? session.capabilities.join(", ") : null,
    session.expires_at ? `expires ${formatTime(session.expires_at)}` : null,
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <List.Item
      description={details}
      trailing={
        <Flex align="center" gap="3">
          <Status tone={peerTone[session.state]}>{peerLabel[session.state]}</Status>
          <Button size="sm" variant="secondary" disabled={busy} onClick={() => onRevoke(session.peer_id)}>
            <Unplug size={14} />
            {session.state === "pending" ? "Cancel" : "Disconnect"}
          </Button>
        </Flex>
      }
    >
      {session.name || session.peer_id}
    </List.Item>
  );
}

export function Remote({
  peers,
  loading,
  refresh,
}: Readonly<{
  peers: PeersState | null;
  loading: boolean;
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
        <Flex direction="column" gap="6">
          <ErrorNotice error={actionError} />

          <Section size="1">
            <Flex direction="column" gap="4">
              <List.Section
                title="Being Assisted (Helper)"
                description="Join a colleague's one-time LAN invite over pinned TLS 1.3. Credentials stay in memory only and never survive a backend restart."
              >
                {inbound ? (
                  <>
                    <List.Item
                      description={`${inbound.remote_address || inbound.peer_id} · ${inbound.capabilities.join(", ")}`}
                      trailing={<Status tone={peerTone[inbound.state]}>{peerLabel[inbound.state]}</Status>}
                    >
                      {inbound.name || inbound.peer_id}
                    </List.Item>
                    <List.Item
                      description="Closing or quitting the desktop keeps the backend assisting quietly until you end the session or it times out after 30 minutes of inactivity."
                      trailing={
                        <Flex align="center" gap="2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={busy}
                            onClick={() => void handleTogglePause()}
                          >
                            {inbound.state === "paused" ? <Play size={14} /> : <Pause size={14} />}
                            {inbound.state === "paused" ? "Resume" : "Pause"}
                          </Button>
                          <Button size="sm" variant="destructive" disabled={busy} onClick={() => void handleLeave()}>
                            <Unplug size={14} />
                            End session
                          </Button>
                        </Flex>
                      }
                    >
                      Controls
                    </List.Item>
                  </>
                ) : (
                  <List.Item description="Paste a flint://assist invite link to verify the initiator's TLS identity before allowing access.">
                    No active inbound assistance
                  </List.Item>
                )}
              </List.Section>

              {!inbound ? (
                <Flex direction="column" gap="3">
                  <TextArea
                    aria-label="Invite URI"
                    monospaced
                    placeholder="flint://assist?v=1&p=..."
                    rows={3}
                    value={joinInput}
                    onChange={(event) => setJoinInput(event.target.value)}
                    spellCheck={false}
                  />
                  <Flex align="center" gap="3" wrap="wrap">
                    <TextField.Root
                      aria-label="Node display name"
                      placeholder="Optional node name (defaults to hostname)"
                      value={helperName}
                      onChange={(event) => setHelperName(event.target.value)}
                    />
                    <Button disabled={busy || !joinInput.trim()} onClick={() => void handleInspect()}>
                      <Link2 size={14} />
                      Inspect & join
                    </Button>
                  </Flex>
                </Flex>
              ) : null}

              {inbound ? (
                <List.Section title="Recent Remote Activity">
                  {activity.data && activity.data.length > 0 ? (
                    activity.data.slice(0, 15).map((entry, idx) => (
                      <List.Item
                        key={`${entry.timestamp}-${idx}`}
                        description={`${entry.target} · ${entry.summary} · ${formatTime(entry.timestamp)}`}
                        trailing={<Badge>{entry.outcome}</Badge>}
                      >
                        {entry.action}
                      </List.Item>
                    ))
                  ) : (
                    <List.Item description="Remote operations performed by the initiator appear here.">
                      No activity recorded yet
                    </List.Item>
                  )}
                </List.Section>
              ) : null}
            </Flex>
          </Section>

          <Section size="1">
            <Flex direction="column" gap="4">
              <List.Section
                title="Assisting Others (Initiator)"
                description="Generate a one-time LAN invite so a helper can connect their Flint node to your backend."
              >
                {outbound.length > 0 ? (
                  outbound.map((session) => (
                    <PeerRow
                      key={session.peer_id}
                      session={session}
                      busy={busy}
                      onRevoke={(id) => void handleRevoke(id)}
                    />
                  ))
                ) : (
                  <List.Item description="Invited and connected remote nodes appear here and in Applications.">
                    No remote nodes connected
                  </List.Item>
                )}
              </List.Section>

              <Flex align="center" gap="3" wrap="wrap">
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

              {createdInvite ? (
                <Callout.Root tone="info">
                  <Callout.Body>
                    <Callout.Title>
                      One-time invite created (expires {formatTime(createdInvite.expires_at)})
                    </Callout.Title>
                    <Flex direction="column" gap="2">
                      <Code block>{createdInvite.invite}</Code>
                      <Flex align="center" gap="3">
                        <Button size="sm" variant="secondary" onClick={() => void handleCopyInvite()}>
                          <Copy size={14} />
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
            </Flex>
          </Section>
        </Flex>
      </Page.Content>

      <AlertDialog.Root open={inspected !== null} onOpenChange={(open) => !open && setInspected(null)}>
        <AlertDialog.Content>
          <AlertDialog.Title>Allow remote assistance?</AlertDialog.Title>
          <AlertDialog.Description>
            {inspected ? (
              <Flex direction="column" gap="2">
                <Text>
                  Verified initiator: <strong>{inspected.initiator_name}</strong> ({inspected.selected_address})
                </Text>
                <Text size="label" tone="muted">
                  Capabilities: {inspected.capabilities.join(", ")} · Expires {formatTime(inspected.expires_at)}
                </Text>
                <Text size="label" tone="muted">
                  TLS SPKI fingerprint: <Code>{inspected.fingerprint}</Code>
                </Text>
                <Text size="label" tone="muted">
                  This authorizes the session once for local DCC discovery, attach, preview, and shell execution. You
                  can pause or end it at any time.
                </Text>
              </Flex>
            ) : (
              <EmptyState>
                <EmptyState.Illustration>
                  <ShieldAlert size={20} />
                </EmptyState.Illustration>
                <EmptyState.Title>No invite selected</EmptyState.Title>
              </EmptyState>
            )}
          </AlertDialog.Description>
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
