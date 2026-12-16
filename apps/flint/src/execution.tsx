import { Badge, Callout, Code, Flex, Heading, Icon, IconButton, Text, Tooltip } from "@cairn/ui";
import { Check, Copy } from "lucide-react";
import { useState } from "react";
import type { Execution, ExecutionStatus } from "./backend.js";

function statusTone(status: ExecutionStatus) {
  return status === "succeeded" ? "success" : status === "failed" ? "danger" : "neutral";
}

function statusLabel(status: ExecutionStatus) {
  return status.charAt(0).toUpperCase() + status.slice(1);
}

export function ExecutionStatusBadge({ status }: Readonly<{ status: ExecutionStatus }>) {
  return <Badge tone={statusTone(status)}>{statusLabel(status)}</Badge>;
}

export function OutputBlock({ title, children }: Readonly<{ title: string; children: string }>) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(children);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard access can be unavailable in restricted contexts.
    }
  };
  return (
    <Flex direction="column" gap="2" minWidth="0">
      <Flex align="center" justify="between" gap="2">
        <Heading as="h2" size="label" tone="muted">
          {title}
        </Heading>
        <Tooltip content={copied ? "Copied" : `Copy ${title.toLowerCase()}`}>
          <IconButton aria-label={`Copy ${title.toLowerCase()}`} size="sm" variant="ghost" onClick={() => void copy()}>
            <Icon glyph={copied ? Check : Copy} size="xs" />
          </IconButton>
        </Tooltip>
      </Flex>
      <Code aria-label={title} block>
        {children}
      </Code>
    </Flex>
  );
}

export function ExecutionOutput({
  execution,
  showCode = false,
}: Readonly<{ execution: Execution; showCode?: boolean }>) {
  const errors = [execution.stderr, execution.traceback].filter(Boolean).join("\n");
  const silent = !execution.stdout && !errors && !execution.error;
  return (
    <Flex direction="column" gap="4" minWidth="0">
      {execution.error ? (
        <Callout.Root tone="danger">
          <Callout.Body>
            <Callout.Title>Execution failed</Callout.Title>
            <Callout.Text>{execution.error.message}</Callout.Text>
          </Callout.Body>
        </Callout.Root>
      ) : null}
      {execution.stdout ? <OutputBlock title="Output">{execution.stdout}</OutputBlock> : null}
      {errors ? <OutputBlock title="Error output">{errors}</OutputBlock> : null}
      {silent ? <Text tone="muted">{execution.status === "running" ? "Running…" : "No output."}</Text> : null}
      {showCode && execution.code != null ? <OutputBlock title="Code">{execution.code}</OutputBlock> : null}
    </Flex>
  );
}
