import { Callout, Flex, Spinner, Text } from "@cairn/ui";
import { useEffect, useState, type ReactNode } from "react";
import type { WorkflowSummary } from "./backend.js";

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

export function formatTime(value: string, options: Intl.DateTimeFormatOptions = compactTime) {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString(undefined, options);
}

export function formatDuration(startedAt: string, finishedAt?: string | null): string | null {
  if (!finishedAt) return null;
  const elapsed = new Date(finishedAt).getTime() - new Date(startedAt).getTime();
  if (!Number.isFinite(elapsed) || elapsed < 0) return null;
  if (elapsed < 1000) return `${Math.round(elapsed)}ms`;
  const seconds = elapsed / 1000;
  if (seconds < 60) return `${seconds < 10 ? seconds.toFixed(1) : Math.round(seconds)}s`;
  const minutes = Math.floor(seconds / 60);
  const rem = Math.round(seconds % 60);
  return rem > 0 ? `${minutes}m ${rem}s` : `${minutes}m`;
}

export function workflowSummary(workflow: WorkflowSummary) {
  const count = workflow.execution_count;
  const updated = formatTime(workflow.updated_at);
  return `${count} ${count === 1 ? "execution" : "executions"} · ${updated}`;
}
