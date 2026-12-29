import { Badge, Callout, Code, Flex, List, Spinner, Text } from "@cairn/ui";
import { useEffect, useState, type ReactNode } from "react";
import type { NetworkAddress, NetworkAddressKind } from "./backend.js";

export const addressKindLabel: Readonly<Record<NetworkAddressKind, string>> = {
  lan: "LAN",
  tailscale: "Tailscale",
  virtual: "Virtual",
  loopback: "Loopback",
  unknown: "Other",
};

export function NetworkAddressItems({ addresses }: Readonly<{ addresses: readonly NetworkAddress[] }>) {
  if (addresses.length === 0) return <List.Item trailing="None">Network addresses</List.Item>;
  return (
    <>
      {addresses.map((network) => (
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
      ))}
    </>
  );
}

export function ErrorNotice({ error, retry }: Readonly<{ error: string; retry?: () => void }>) {
  if (!error) return null;
  return (
    <Callout.Root tone="danger">
      <Callout.Body>
        <Callout.Title>Request failed</Callout.Title>
        <Callout.Text>{error}</Callout.Text>
      </Callout.Body>
      {retry ? (
        <Callout.Actions>
          <Callout.Action label="Try again" onSelect={retry} priority="primary" />
        </Callout.Actions>
      ) : null}
    </Callout.Root>
  );
}

// Loads that finish sooner than the delay show nothing, so a fast response never flashes a placeholder.
export function Deferred({ children, delay = 300 }: Readonly<{ children: ReactNode; delay?: number }>) {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setShown(true), delay);
    return () => clearTimeout(timer);
  }, [delay]);
  return shown ? children : null;
}

export function Loading({ children = "Loading" }: Readonly<{ children?: ReactNode }>) {
  return (
    <Flex align="center" gap="2" p="5" role="status">
      <Spinner size="sm" />
      <Text tone="muted">{children}</Text>
    </Flex>
  );
}

const compactTime: Intl.DateTimeFormatOptions = { dateStyle: "short", timeStyle: "short" };
const shortDate: Intl.DateTimeFormatOptions = { month: "short", day: "numeric" };
const shortDateWithYear: Intl.DateTimeFormatOptions = { month: "short", day: "numeric", year: "numeric" };

export function formatTime(value: string, options: Intl.DateTimeFormatOptions = compactTime) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString(undefined, options);
}

export function formatRelativeTime(value: string, now = Date.now()): string {
  const date = new Date(value);
  const timestamp = date.getTime();
  if (Number.isNaN(timestamp)) return value;
  const elapsed = now - timestamp;
  if (elapsed < 0) return formatTime(value);
  if (elapsed < 45_000) return "Just now";
  const minutes = Math.round(elapsed / 60_000);
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(elapsed / 3_600_000);
  if (hours < 24) return `${hours}h ago`;
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  const targetDay = new Date(date);
  targetDay.setHours(0, 0, 0, 0);
  const days = Math.round((today.getTime() - targetDay.getTime()) / 86_400_000);
  if (days <= 1) return "Yesterday";
  if (days < 7) return `${days}d ago`;
  const sameYear = date.getFullYear() === new Date(now).getFullYear();
  return date.toLocaleDateString(undefined, sameYear ? shortDate : shortDateWithYear);
}

export function formatElapsed(elapsedMs: number): string | null {
  if (!Number.isFinite(elapsedMs) || elapsedMs < 0) return null;
  if (elapsedMs < 1000) return `${Math.round(elapsedMs)}ms`;
  const seconds = elapsedMs / 1000;
  if (seconds < 60) return `${seconds < 10 ? seconds.toFixed(1) : Math.round(seconds)}s`;
  const minutes = Math.floor(seconds / 60);
  const rem = Math.round(seconds % 60);
  return rem > 0 ? `${minutes}m ${rem}s` : `${minutes}m`;
}

export function formatDuration(startedAt: string, finishedAt?: string | null): string | null {
  if (!finishedAt) return null;
  return formatElapsed(new Date(finishedAt).getTime() - new Date(startedAt).getTime());
}
