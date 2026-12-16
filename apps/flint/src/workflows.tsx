import { Badge, Box, EmptyState, Flex, List, ListDetail, Page, PageBar, Skeleton, Text } from "@cairn/ui";
import { RefreshCw } from "lucide-react";
import { readWorkflow, readWorkflows, type App, type Execution, type Workflow } from "./backend.js";
import { ExecutionOutput, ExecutionStatusBadge } from "./execution.js";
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

function appName(apps: readonly App[], id: string) {
  return apps.find((item) => item.instance_id === id)?.registration?.name ?? id;
}

function executionName(execution: Execution) {
  return execution.name || `Execution ${execution.execution_id}`;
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
          <ExecutionStatusBadge status={execution.status} />
          <Text size="label" tone="muted">
            {meta}
          </Text>
        </Flex>
        <ExecutionOutput execution={execution} showCode />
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
                trailing={<ExecutionStatusBadge status={execution.status} />}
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
