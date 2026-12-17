import {
  Badge,
  Box,
  CodeBlock,
  Flex,
  Icon,
  IconButton,
  Page,
  Separator,
  Spinner,
  Status,
  Text,
  Tooltip,
  type CodeLanguage,
} from "@cairn/ui";
import { Check, Copy, WrapText } from "lucide-react";
import { useState } from "react";
import type { Execution, ExecutionStatus } from "./backend.js";

const languageLabels: Readonly<Record<CodeLanguage, string>> = {
  bash: "Shell",
  csharp: "C#",
  css: "CSS",
  json: "JSON",
  powershell: "PowerShell",
  python: "Python",
  tsx: "TSX",
};

const hostLanguages: Readonly<Record<string, CodeLanguage>> = {
  blender: "python",
  houdini: "python",
  max: "python",
  maya: "python",
  shell: "powershell",
  standalone_csharp: "csharp",
  standalone_python: "python",
  unity: "csharp",
  unreal: "python",
};

function statusTone(status: ExecutionStatus) {
  return status === "succeeded" ? "success" : status === "failed" ? "danger" : "info";
}

function statusLabel(status: ExecutionStatus) {
  return status.charAt(0).toUpperCase() + status.slice(1);
}

function inferLanguageFromCode(code?: string | null): CodeLanguage | undefined {
  if (!code) return undefined;
  const trimmed = code.trim();
  if (!trimmed) return undefined;

  if (
    /^\s*using\s+[A-Z][\w.]*\s*;/m.test(trimmed) ||
    /^\s*(?:public|private|internal|protected|static|sealed|abstract)?\s*(?:class|struct|interface|record|namespace)\s+[A-Za-z_]\w*\s*(?::|\{)/m.test(
      trimmed,
    ) ||
    /\b(?:Console\.Write(?:Line)?|Debug\.Log(?:Warning|Error)?)\s*\(/.test(trimmed)
  ) {
    return "csharp";
  }

  if (
    /^\s*(?:import\s+[A-Za-z_][\w.,\s]*|from\s+[A-Za-z_.][\w.]*\s+import\s+)/m.test(trimmed) ||
    /^\s*(?:async\s+)?def\s+[A-Za-z_]\w*\s*\(/m.test(trimmed) ||
    /^\s*class\s+[A-Za-z_]\w*(?:\([^)]*\))?\s*:/m.test(trimmed) ||
    /^\s*(?:elif\s+.+|except(?:\s+.+)?|finally)\s*:/m.test(trimmed) ||
    /\b(?:print|len|isinstance|enumerate)\s*\(/.test(trimmed) ||
    /\b(?:bpy|unreal|maya|hou|pymxs)\.[A-Za-z_]/.test(trimmed)
  ) {
    return "python";
  }

  if (
    /\b(?:Get|Set|New|Remove|Test|Write|Start|Stop|Select|Where|ForEach|Measure|Invoke)-[A-Z][a-zA-Z]+\b/.test(
      trimmed,
    ) ||
    /\$env:[A-Za-z_]\w*/i.test(trimmed) ||
    /\b-ErrorAction\b/.test(trimmed)
  ) {
    return "powershell";
  }

  if (/^#!\/(?:usr\/bin\/env\s+)?(?:ba|z|da)?sh\b/.test(trimmed)) {
    return "bash";
  }

  return undefined;
}

export function inferCodeLanguage(host?: string, instanceId?: string, code?: string | null): CodeLanguage | undefined {
  if (host && host in hostLanguages) return hostLanguages[host];
  if (instanceId) {
    for (const [prefix, language] of Object.entries(hostLanguages)) {
      if (instanceId === prefix || instanceId.startsWith(`${prefix}-`) || instanceId.startsWith(`${prefix}_`)) {
        return language;
      }
    }
  }
  return inferLanguageFromCode(code);
}

export function codeLanguageLabel(language?: CodeLanguage): string | null {
  return language ? languageLabels[language] : null;
}

export type ExecutionOutputSegment = Readonly<{
  kind: "stdout" | "error";
  text: string;
}>;

export function executionErrorText(execution: Execution): string {
  const stream = [execution.stderr, execution.traceback].filter(Boolean).join("\n");
  if (stream) return stream;
  return execution.error?.message.trim() || execution.error?.code || "";
}

export function executionOutputSegments(execution: Execution): readonly ExecutionOutputSegment[] {
  const segments: ExecutionOutputSegment[] = [];
  if (execution.stdout) segments.push({ kind: "stdout", text: execution.stdout });
  const errorText = executionErrorText(execution);
  if (errorText) segments.push({ kind: "error", text: errorText });
  return segments;
}

export function executionOutputText(execution: Execution): string {
  return executionOutputSegments(execution)
    .map((segment) => segment.text)
    .join("\n");
}

export function ExecutionStatusBadge({ status }: Readonly<{ status: ExecutionStatus }>) {
  return <Badge tone={statusTone(status)}>{statusLabel(status)}</Badge>;
}

export function ExecutionStatusIndicator({ status }: Readonly<{ status: ExecutionStatus }>) {
  if (status === "running") return <Spinner size="sm" aria-label="Running" />;
  return <Status tone={statusTone(status)} aria-label={statusLabel(status)} />;
}

export function WrapToggleButton({
  wrapped,
  onToggle,
}: Readonly<{
  wrapped: boolean;
  onToggle: () => void;
}>) {
  return (
    <Tooltip content={wrapped ? "Disable line wrap" : "Wrap lines"}>
      <IconButton
        aria-label={wrapped ? "Disable line wrap" : "Wrap lines"}
        aria-pressed={wrapped}
        size="sm"
        variant="ghost"
        onClick={onToggle}
      >
        <Icon glyph={WrapText} size="xs" />
      </IconButton>
    </Tooltip>
  );
}

export function CopyButton({ text, label }: Readonly<{ text: string; label: string }>) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard access can be unavailable in restricted contexts.
    }
  };
  return (
    <Tooltip content={copied ? "Copied" : label}>
      <IconButton aria-label={label} size="sm" variant="ghost" onClick={() => void copy()}>
        <Icon glyph={copied ? Check : Copy} size="xs" />
      </IconButton>
    </Tooltip>
  );
}

// Unified execution output view shared by Execution detail (flush) and Quick Run (panel).
export function ExecutionOutput({
  execution,
  variant = "panel",
  wrap: controlledWrap,
}: Readonly<{
  execution: Execution;
  variant?: "panel" | "flush";
  wrap?: boolean;
}>) {
  const [localWrap, setLocalWrap] = useState(false);
  const wrapped = controlledWrap ?? localWrap;
  const segments = executionOutputSegments(execution);

  if (segments.length === 0) {
    const empty = (
      <Flex align="center" gap="2">
        {execution.status === "running" ? <Spinner size="sm" /> : null}
        <Text tone="muted">{execution.status === "running" ? "Running…" : "No output."}</Text>
      </Flex>
    );
    return variant === "flush" ? <Page.Content>{empty}</Page.Content> : empty;
  }

  const onlyError = segments.length === 1 && segments[0]!.kind === "error";
  const label = onlyError ? "Error output" : "Output";
  const copyText = segments.map((segment) => segment.text).join("\n");
  const panelChrome =
    variant === "panel"
      ? {
          label,
          maxHeight: "md" as const,
          actions: (
            <>
              <WrapToggleButton wrapped={wrapped} onToggle={() => setLocalWrap((value) => !value)} />
              <CopyButton text={copyText} label={`Copy ${label.toLowerCase()}`} />
            </>
          ),
        }
      : {};

  const body =
    segments.length === 1 ? (
      segments[0]!.text
    ) : (
      <Flex direction="column" gap="4" minWidth="0">
        <Box>{segments[0]!.text}</Box>
        <Separator />
        <Text as="div" tone="danger">
          {segments[1]!.text}
        </Text>
      </Flex>
    );

  return (
    <CodeBlock
      {...panelChrome}
      aria-label={label}
      tone={onlyError ? "danger" : "neutral"}
      variant={variant}
      wrap={wrapped}
    >
      {body}
    </CodeBlock>
  );
}
