import {
  Badge,
  Box,
  Callout,
  Code,
  EmptyState,
  Flex,
  Heading,
  Icon,
  IconButton,
  List,
  ListDetail,
  Page,
  PageBar,
  Skeleton,
  Text,
  Tooltip,
} from "@cairn/ui";
import { Check, Copy, RefreshCw } from "lucide-react";
import { useState } from "react";
import { readWorkflow, readWorkflows, type App, type Execution, type Workflow } from "./backend.js";
import { executionPath, navigate, workflowPath } from "./navigation.js";
import { useResource } from "./resource.js";
import { Deferred, ErrorNotice, formatDuration, formatTime, workflowSummary } from "./shared.js";

const placeholderNames = ["Export scene assets", "Rebuild lighting", "Publish animation"];

function PlaceholderRows({
  label,
  description,
  trailing,
}: Readonly<{ label: string; description: string; trailing?: string }>) {
  return (
    <Box aria-busy>
      <List.Root label={label}>
        {placeholderNames.map((name) => (
          <List.Item
            key={name}
            inert
            description={<Skeleton>{description}</Skeleton>}
            trailing={trailing ? <Skeleton>{trailing}</Skeleton> : undefined}
          >
            <Skeleton>{name}</Skeleton>
          </List.Item>
        ))}
      </List.Root>
    </Box>
  );
}

function statusTone(status: string) {
  return status === "succeeded" ? "success" : status === "failed" ? "danger" : "neutral";
}

function statusLabel(status: string) {
  return status.charAt(0).toUpperCase() + status.slice(1);
}

function appName(apps: readonly App[], id: string) {
  return apps.find((item) => item.instance_id === id)?.registration?.name ?? id;
}

function executionName(execution: Execution) {
  return execution.name || `Execution ${execution.execution_id}`;
}

function OutputBlock({ title, children }: Readonly<{ title: string; children: string }>) {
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

function ExecutionPage({
  workflow,
  execution,
  apps,
}: Readonly<{
  workflow: Workflow;
  execution: Execution | undefined;
  apps: readonly App[];
}>) {
  const back = <PageBar.Back label="Back to workflow" onSelect={() => navigate(workflowPath(workflow.workflow_id))} />;
  if (!execution) {
    return (
      <Page.Root>
        <PageBar.Root>
          {back}
          <PageBar.Title>Execution</PageBar.Title>
        </PageBar.Root>
        <Page.Content>
          <EmptyState>
            <EmptyState.Title>Execution not found</EmptyState.Title>
          </EmptyState>
        </Page.Content>
      </Page.Root>
    );
  }
  const status = execution.status;
  const errors = [execution.stderr, execution.traceback].filter(Boolean).join("\n");
  const silent = !execution.stdout && !errors && !execution.error;
  const meta = [
    appName(apps, execution.instance_id),
    formatTime(execution.started_at),
    formatDuration(execution.started_at, execution.finished_at),
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Page.Root>
      <PageBar.Root>
        {back}
        <PageBar.Title>{executionName(execution)}</PageBar.Title>
        <PageBar.Subtitle>{workflow.name || "Untitled workflow"}</PageBar.Subtitle>
      </PageBar.Root>
      <Page.Content>
        <Flex align="center" gap="3" wrap="wrap" minWidth="0">
          <Badge tone={statusTone(status)}>{statusLabel(status)}</Badge>
          <Text size="label" tone="muted">
            {meta}
          </Text>
        </Flex>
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
        {silent ? <Text tone="muted">{status === "running" ? "Running…" : "No output."}</Text> : null}
        {execution.code != null ? <OutputBlock title="Code">{execution.code}</OutputBlock> : null}
      </Page.Content>
    </Page.Root>
  );
}

function WorkflowPage({
  workflow,
  apps,
}: Readonly<{
  workflow: Workflow;
  apps: readonly App[];
}>) {
  return (
    <Flex direction="column" gap="5" minWidth="0">
      {workflow.description ? (
        <Text as="p" tone="muted" wrap="pretty">
          {workflow.description}
        </Text>
      ) : null}
      {workflow.execs.length === 0 ? (
        <Text tone="muted">No executions yet.</Text>
      ) : (
        <List.Section title="Executions">
          {workflow.execs.map((execution) => {
            const summary = [
              appName(apps, execution.instance_id),
              formatTime(execution.started_at),
              formatDuration(execution.started_at, execution.finished_at),
            ]
              .filter(Boolean)
              .join(" · ");
            return (
              <List.Item
                key={execution.execution_id}
                href={`#/${executionPath(workflow.workflow_id, execution.execution_id)}`}
                description={summary}
                trailing={<Badge tone={statusTone(execution.status)}>{statusLabel(execution.status)}</Badge>}
              >
                {executionName(execution)}
              </List.Item>
            );
          })}
        </List.Section>
      )}
    </Flex>
  );
}

export function Workflows({
  selectedId,
  executionId,
  apps,
}: Readonly<{
  selectedId?: string;
  executionId?: string;
  apps: readonly App[];
}>) {
  const index = useResource("workflows", readWorkflows, 3000);
  const selected = useResource(selectedId ? `workflow:${selectedId}` : null, () => readWorkflow(selectedId!), 1500);
  return (
    <ListDetail.Root
      resizable
      pane={selectedId ? "detail" : "list"}
      onPaneChange={(pane) => {
        if (pane === "list") navigate("workflows");
      }}
    >
      <ListDetail.List label="Workflows">
        <Page.Root>
          <PageBar.Root>
            <PageBar.Title>Workflows</PageBar.Title>
            <PageBar.Action icon={RefreshCw} label="Refresh workflows" onSelect={index.reload} />
          </PageBar.Root>
          {index.error ? (
            <Page.Content>
              <ErrorNotice error={index.error} retry={index.reload} />
            </Page.Content>
          ) : null}
          {index.loading && !index.data ? (
            <Deferred>
              <PlaceholderRows label="Loading workflows" description="12 executions · Yesterday" />
            </Deferred>
          ) : null}
          {index.data?.length === 0 ? (
            <Page.Content>
              <EmptyState>
                <EmptyState.Title>No workflows yet</EmptyState.Title>
              </EmptyState>
            </Page.Content>
          ) : null}
          <List.Root>
            {index.data?.map((item) => (
              <List.Item
                key={item.workflow_id}
                selected={selectedId === item.workflow_id}
                onClick={() => navigate(workflowPath(item.workflow_id))}
                title={formatTime(item.updated_at)}
                description={workflowSummary(item)}
                trailing={item.running_count > 0 ? <Badge size="sm">{item.running_count} running</Badge> : undefined}
              >
                {item.name || "Untitled workflow"}
              </List.Item>
            ))}
          </List.Root>
        </Page.Root>
      </ListDetail.List>
      <ListDetail.Detail key={JSON.stringify([selectedId, executionId])} label="Workflow details">
        {executionId && selected.data ? (
          <ExecutionPage
            workflow={selected.data}
            execution={selected.data.execs.find((item) => item.execution_id === executionId)}
            apps={apps}
          />
        ) : (
          <Page.Root>
            <PageBar.Root>
              <PageBar.Title>{selected.data?.name || (selectedId ? "Workflow" : "")}</PageBar.Title>
              {selectedId ? (
                <PageBar.Action icon={RefreshCw} label="Refresh execution records" onSelect={selected.reload} />
              ) : null}
            </PageBar.Root>
            <Page.Content>
              {!selectedId ? (
                <EmptyState>
                  <EmptyState.Title>Select a workflow</EmptyState.Title>
                </EmptyState>
              ) : null}
              {selected.error ? <ErrorNotice error={selected.error} retry={selected.reload} /> : null}
              {selected.loading && !selected.data ? (
                <Deferred>
                  <PlaceholderRows label="Loading executions" description="Maya session · 10:24" trailing="succeeded" />
                </Deferred>
              ) : null}
              {selected.data ? <WorkflowPage workflow={selected.data} apps={apps} /> : null}
            </Page.Content>
          </Page.Root>
        )}
      </ListDetail.Detail>
    </ListDetail.Root>
  );
}
