import {
  Box,
  CodeBlock,
  EmptyState,
  Flex,
  Link,
  List,
  ListDetail,
  Page,
  PageBar,
  SegmentedControl,
  Skeleton,
  Spinner,
  Status,
  Tabs,
  Text,
} from "@cairn/ui";
import { ChevronDown, ChevronUp, RefreshCw } from "lucide-react";
import { useMemo, useState } from "react";
import { readWorkflow, readWorkflows, type App, type Execution } from "./backend.js";
import {
  CopyButton,
  ExecutionOutput,
  ExecutionStatusIndicator,
  WrapToggleButton,
  codeLanguageLabel,
  executionErrorText,
  executionOutputText,
  inferCodeLanguage,
} from "./execution.js";
import { appPath, executionPath, navigate, workflowPath } from "./navigation.js";
import { useResource } from "./resource.js";
import { Deferred, ErrorNotice, formatDuration, formatRelativeTime, formatTime } from "./shared.js";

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

function findApp(apps: readonly App[], id: string) {
  return apps.find((item) => item.instance_id === id);
}

function appName(apps: readonly App[], id: string) {
  return findApp(apps, id)?.registration?.name ?? id;
}

function executionName(execution: Execution) {
  return execution.name || `Execution ${execution.execution_id}`;
}

type ExecutionTab = "output" | "code";

function ExecutionPage({
  workflowId,
  executions,
  executionId,
  apps,
}: Readonly<{
  workflowId: string;
  executions: readonly Execution[];
  executionId: string;
  apps: readonly App[];
}>) {
  const back = <PageBar.Back label="Back to workflow" onSelect={() => navigate(workflowPath(workflowId))} />;
  const index = executions.findIndex((item) => item.execution_id === executionId);
  const execution = index >= 0 ? executions[index] : undefined;
  const errorText = execution ? executionErrorText(execution) : "";
  const outputText = execution ? executionOutputText(execution) : "";
  const hasCode = execution?.code != null;
  const defaultTab: ExecutionTab =
    execution && !outputText && execution.status !== "running" && hasCode ? "code" : "output";
  const [tab, setTab] = useState<ExecutionTab>(defaultTab);
  const [wrapped, setWrapped] = useState(false);

  if (!execution) {
    return (
      <Page.Root layout="viewport" width="full">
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

  const activeTab: ExecutionTab = tab === "code" && !hasCode ? "output" : tab;
  const previous = index > 0 ? executions[index - 1] : undefined;
  const next = index >= 0 && index < executions.length - 1 ? executions[index + 1] : undefined;
  const matchedApp = findApp(apps, execution.instance_id);
  const target = matchedApp?.registration?.name ?? execution.instance_id;
  const startedFull = formatTime(execution.started_at);
  const startedRelative = formatRelativeTime(execution.started_at);
  const duration = formatDuration(execution.started_at, execution.finished_at);
  const codeLanguage = inferCodeLanguage(matchedApp?.host, execution.instance_id, execution.code);
  const languageTag = codeLanguageLabel(codeLanguage);
  const codeText = execution.code ?? "";
  const codeLineCount = codeText.replaceAll("\r\n", "\n").split("\n").length;
  const activeText = activeTab === "code" ? codeText : outputText;
  const hasActiveText = activeText.length > 0;

  const tabActions = (
    <Flex align="center" gap="2">
      {activeTab === "code" && languageTag ? (
        <Text size="caption" tone="subtle">
          {languageTag}
        </Text>
      ) : null}
      {hasActiveText ? (
        <Flex align="center" gap="1">
          <WrapToggleButton wrapped={wrapped} onToggle={() => setWrapped((value) => !value)} />
          <CopyButton text={activeText} label={activeTab === "code" ? "Copy code" : "Copy output"} />
        </Flex>
      ) : null}
    </Flex>
  );

  return (
    <Tabs.Root value={activeTab} onValueChange={(value) => setTab(value as ExecutionTab)}>
      <Page.Root layout="viewport" width="full">
        <PageBar.Root>
          {back}
          <PageBar.Title leading={<ExecutionStatusIndicator status={execution.status} />}>
            {executionName(execution)}
          </PageBar.Title>
          <PageBar.Subtitle>
            {matchedApp ? (
              <Link href={`#/${appPath(matchedApp.instance_id)}`} underline="hover">
                {target}
              </Link>
            ) : (
              <span>{target}</span>
            )}
            {" · "}
            <span title={startedFull}>{startedRelative}</span>
            {duration ? ` · ${duration}` : null}
          </PageBar.Subtitle>
          {executions.length > 1 ? (
            <PageBar.Meta>
              {index + 1} / {executions.length}
            </PageBar.Meta>
          ) : null}
          {executions.length > 1 ? (
            <>
              <PageBar.Action
                icon={ChevronUp}
                label="Previous execution"
                disabled={!previous}
                onSelect={() => {
                  if (previous) navigate(executionPath(workflowId, previous.execution_id));
                }}
              />
              <PageBar.Action
                icon={ChevronDown}
                label="Next execution"
                disabled={!next}
                onSelect={() => {
                  if (next) navigate(executionPath(workflowId, next.execution_id));
                }}
              />
            </>
          ) : null}
          <PageBar.TabList actions={tabActions} variant="underline">
            <Tabs.Trigger value="output">
              <Flex align="center" gap="2">
                <span>Output</span>
                {errorText ? <Status tone="danger" aria-label="Has error output" /> : null}
              </Flex>
            </Tabs.Trigger>
            {hasCode ? <Tabs.Trigger value="code">Code</Tabs.Trigger> : null}
          </PageBar.TabList>
        </PageBar.Root>
        <Page.Viewport>
          <Tabs.Content value="output">
            <ExecutionOutput execution={execution} variant="flush" wrap={wrapped} />
          </Tabs.Content>
          {hasCode ? (
            <Tabs.Content value="code">
              <CodeBlock
                aria-label="Code"
                language={codeLanguage}
                lineNumbers={codeLineCount > 1}
                variant="flush"
                wrap={wrapped}
              >
                {codeText}
              </CodeBlock>
            </Tabs.Content>
          ) : null}
        </Page.Viewport>
      </Page.Root>
    </Tabs.Root>
  );
}

type StatusFilter = "all" | "failed" | "running";

function WorkflowPage({
  workflowId,
  executions,
  apps,
}: Readonly<{
  workflowId: string;
  executions: readonly Execution[];
  apps: readonly App[];
}>) {
  const [filter, setFilter] = useState<StatusFilter>("all");
  const failedCount = executions.filter((item) => item.status === "failed").length;
  const runningCount = executions.filter((item) => item.status === "running").length;
  const activeFilter: StatusFilter =
    (filter === "failed" && failedCount === 0) || (filter === "running" && runningCount === 0) ? "all" : filter;
  const visible = useMemo(
    () => (activeFilter === "all" ? executions : executions.filter((item) => item.status === activeFilter)),
    [executions, activeFilter],
  );
  const showFilter =
    executions.length > 1 &&
    ((failedCount > 0 && failedCount < executions.length) || (runningCount > 0 && runningCount < executions.length));

  if (executions.length === 0) {
    return (
      <EmptyState>
        <EmptyState.Title>No executions yet</EmptyState.Title>
      </EmptyState>
    );
  }

  return (
    <List.Section
      title="Executions"
      actions={
        showFilter ? (
          <SegmentedControl.Root
            aria-label="Filter executions"
            size="sm"
            value={activeFilter}
            onValueChange={(value) => setFilter(value as StatusFilter)}
          >
            <SegmentedControl.Item value="all">All</SegmentedControl.Item>
            {failedCount > 0 ? <SegmentedControl.Item value="failed">Failed</SegmentedControl.Item> : null}
            {runningCount > 0 ? <SegmentedControl.Item value="running">Running</SegmentedControl.Item> : null}
          </SegmentedControl.Root>
        ) : undefined
      }
    >
      {visible.map((execution) => {
        const target = appName(apps, execution.instance_id);
        const started = formatRelativeTime(execution.started_at);
        const duration = formatDuration(execution.started_at, execution.finished_at);
        const summary =
          execution.status === "failed" && execution.error?.message
            ? `${target} · ${execution.error.message}`
            : `${target} · ${started}`;
        return (
          <List.Item
            key={execution.execution_id}
            href={`#/${executionPath(workflowId, execution.execution_id)}`}
            leading={<ExecutionStatusIndicator status={execution.status} />}
            title={formatTime(execution.started_at)}
            description={summary}
            trailing={duration ?? undefined}
          >
            {executionName(execution)}
          </List.Item>
        );
      })}
    </List.Section>
  );
}

export function Workflows({
  selectedId,
  executionId,
  apps,
  refreshVersion = 0,
}: Readonly<{
  selectedId?: string;
  executionId?: string;
  apps: readonly App[];
  refreshVersion?: number;
}>) {
  const index = useResource("workflows", readWorkflows, 0, refreshVersion);
  const selected = useResource(
    selectedId ? `workflow:${selectedId}` : null,
    () => readWorkflow(selectedId!),
    0,
    refreshVersion,
  );
  const [query, setQuery] = useState("");
  const workflows = index.data ?? [];
  const trimmed = query.trim().toLowerCase();
  const filtered = useMemo(
    () =>
      trimmed.length === 0
        ? workflows
        : workflows.filter(
            (item) =>
              item.name.toLowerCase().includes(trimmed) ||
              item.description.toLowerCase().includes(trimmed) ||
              item.workflow_id.toLowerCase().includes(trimmed),
          ),
    [workflows, trimmed],
  );
  // Display newest executions first; backend stores them in submission order.
  const executions = useMemo(() => (selected.data ? [...selected.data.execs].reverse() : []), [selected.data]);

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
            {workflows.length > 0 ? (
              <PageBar.Search label="Filter workflows" placeholder="Filter…" value={query} onValueChange={setQuery} />
            ) : null}
            <PageBar.Action icon={RefreshCw} label="Refresh workflows" onSelect={index.reload} />
          </PageBar.Root>
          {index.error ? (
            <Page.Content>
              <ErrorNotice error={index.error} retry={index.reload} />
            </Page.Content>
          ) : null}
          {index.loading && !index.data ? (
            <Deferred>
              <PlaceholderRows label="Loading workflows" description="Inspect scene and update assets" />
            </Deferred>
          ) : null}
          {index.data?.length === 0 ? (
            <Page.Content>
              <EmptyState>
                <EmptyState.Title>No workflows yet</EmptyState.Title>
              </EmptyState>
            </Page.Content>
          ) : null}
          {workflows.length > 0 && filtered.length === 0 ? (
            <Page.Content>
              <EmptyState>
                <EmptyState.Title>No matching workflows</EmptyState.Title>
              </EmptyState>
            </Page.Content>
          ) : null}
          {filtered.length > 0 ? (
            <List.Root>
              {filtered.map((item) => (
                <List.Item
                  key={item.workflow_id}
                  selected={selectedId === item.workflow_id}
                  onClick={() => navigate(workflowPath(item.workflow_id))}
                  title={formatTime(item.updated_at)}
                  description={item.description || undefined}
                  trailing={item.running_count > 0 ? <Spinner size="sm" aria-label="Running" /> : undefined}
                >
                  {item.name || "Untitled workflow"}
                </List.Item>
              ))}
            </List.Root>
          ) : null}
        </Page.Root>
      </ListDetail.List>
      <ListDetail.Detail key={JSON.stringify([selectedId, executionId])} label="Workflow details">
        {executionId && selected.data ? (
          <ExecutionPage
            workflowId={selected.data.workflow_id}
            executions={executions}
            executionId={executionId}
            apps={apps}
          />
        ) : (
          <Page.Root>
            <PageBar.Root>
              <PageBar.Title>{selected.data?.name || (selectedId ? "Workflow" : "")}</PageBar.Title>
              {selected.data?.description ? (
                <PageBar.Subtitle title={selected.data.description}>{selected.data.description}</PageBar.Subtitle>
              ) : null}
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
                  <PlaceholderRows label="Loading executions" description="Maya session · 10:24" trailing="24ms" />
                </Deferred>
              ) : null}
              {selected.data ? (
                <WorkflowPage workflowId={selected.data.workflow_id} executions={executions} apps={apps} />
              ) : null}
            </Page.Content>
          </Page.Root>
        )}
      </ListDetail.Detail>
    </ListDetail.Root>
  );
}
