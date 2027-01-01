export type PermissionMode = "never" | "when_necessary" | "always";
export type SandboxMode = "read_only" | "workspace_write" | "full_access";
export type NetworkAccess = "denied" | "localhost" | "allowed";
export type ToolRisk = "read_only" | "sensitive";
export type ApprovalDecision = "allow" | "allow_session" | "deny";

export interface ToolSpec {
  name: string;
  description: string;
  risk: ToolRisk;
}

export interface ProviderDescriptor {
  id: string;
  name: string;
  protocol: string;
  default_model: string;
  configured: boolean;
  models: string[];
  base_url?: string;
  key_hint?: string | null;
  is_custom?: boolean;
  context_window?: number | null;
  source?: string;
}

export interface ProvidersState {
  default_provider: string | null;
  default_model: string | null;
  providers: ProviderDescriptor[];
}

export interface ProviderUpsertPayload {
  id: string;
  name: string;
  protocol: string;
  base_url: string;
  api_key?: string;
  clear_key?: boolean;
  default_model: string;
  models?: string[];
  context_window?: number | null;
  set_default?: boolean;
}

export interface ProviderTestPayload {
  id?: string;
  protocol: string;
  base_url: string;
  api_key?: string;
}

export interface ToolCall {
  id: string;
  name: string;
  args: string;
}

export interface ToolResult {
  call_id: string;
  name: string;
  output: string;
  is_error: boolean;
}

export interface Message {
  role: "system" | "user" | "assistant" | "tool";
  content: string;
  tool_calls: ToolCall[];
  tool_call_id?: string;
  tool_name?: string;
  reasoning?: string;
}

export interface WorkspaceSnapshot {
  id: string;
  name: string;
  path: string;
}

export interface SessionInfo {
  id: string;
  workspace_id: string;
  title: string;
  thread_name: string;
  locked_by: string | null;
  observer_count: number;
  permission_mode: PermissionMode;
  provider: string;
  model: string;
  tools: ToolSpec[];
  active_skills: string[];
  sandbox_mode: SandboxMode;
  network_access: NetworkAccess;
}

export interface SkillSpec {
  name: string;
  description: string;
  scope: "workspace" | "global";
  path: string;
  dir: string;
  sibling_files: string[];
}

export interface StateSnapshot {
  type: "state_snapshot";
  workspaces: WorkspaceSnapshot[];
  sessions: SessionInfo[];
}

export type PlanItemStatus = "pending" | "in_progress" | "completed" | "cancelled";

export interface PlanItem {
  id: string;
  content: string;
  status: PlanItemStatus;
  note?: string;
}

export type HistoryEntry =
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "message";
      message: Message;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "model_switch";
      from_provider: string;
      from_model: string;
      to_provider: string;
      to_model: string;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "permission_change";
      mode: PermissionMode;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "plan_mode_change";
      enabled: boolean;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "sandbox_change";
      mode: SandboxMode;
      network: NetworkAccess;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "skill_change";
      name: string;
      active: boolean;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "compaction";
      summary: string;
      compacted_up_to_seq: number;
      first_kept_seq: number;
      tokens_before: number;
      tokens_after: number;
      compacted_by_provider: string;
      compacted_by_model: string;
      used_fallback: boolean;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "plan_update";
      explanation?: string | null;
      items: PlanItem[];
      from_tool?: boolean;
    }
  | {
      seq: number;
      timestamp_ms: number;
      provider: string;
      model: string;
      kind: "reset";
    };

export type StopReason = "final_answer" | "max_steps_reached";

export type ProtocolEvent =
  | {
      type: "session_ready";
      session_id: string;
      permission_mode: PermissionMode;
      provider: string;
      model: string;
      tools: ToolSpec[];
    }
  | { type: "permission_mode_changed"; op_id: string; mode: PermissionMode }
  | { type: "plan_mode_changed"; op_id: string; enabled: boolean }
  | { type: "model_changed"; op_id: string; provider: string; model: string }
  | { type: "sandbox_changed"; op_id: string; mode: SandboxMode; network: NetworkAccess }
  | { type: "session_locked"; session_id: string; locked_by: string }
  | { type: "session_deleted"; session_id: string }
  | StateSnapshot
  | { type: "turn_started"; op_id: string }
  | { type: "step_started"; op_id: string; step: number }
  | {
      type: "model_delta";
      op_id: string;
      step: number;
      kind: "text" | "reasoning";
      delta: string;
    }
  | {
      type: "model_output";
      op_id: string;
      step: number;
      text: string;
      tool_call_count: number;
      reasoning?: string;
    }
  | {
      type: "approval_required";
      op_id: string;
      approval_id: string;
      step: number;
      call: ToolCall;
      reason: string;
    }
  | {
      type: "approval_resolved";
      op_id: string;
      approval_id: string;
      decision: ApprovalDecision;
    }
  | { type: "tool_started"; op_id: string; step: number; call: ToolCall }
  | { type: "tool_finished"; op_id: string; step: number; result: ToolResult }
  | {
      type: "tool_output_delta";
      op_id: string;
      step: number;
      call_id: string;
      tool_name: string;
      stream: string;
      chunk: string;
    }
  | {
      type: "subagent_progress";
      op_id: string;
      subagent_id: string;
      profile: string;
      phase: string;
      step: number;
      detail: string;
    }
  | {
      type: "hook_executed";
      op_id: string;
      step: number;
      event: string;
      command: string;
      ok: boolean;
      blocked: boolean;
      output: string;
    }
  | { type: "compaction_started"; op_id: string; manual: boolean }
  | {
      type: "compaction_completed";
      op_id: string;
      compacted_turns: number;
      kept_turns: number;
      tokens_before: number;
      tokens_after: number;
      used_fallback: boolean;
      skipped_reason: string | null;
    }
  | {
      type: "turn_completed";
      op_id: string;
      reply: string;
      steps: number;
      stop_reason: StopReason;
    }
  | {
      type: "history_snapshot";
      op_id: string;
      messages: Message[];
      entries?: HistoryEntry[];
    }
  | { type: "tools_list"; op_id: string; tools: ToolSpec[] }
  | { type: "skills_list"; op_id: string; skills: SkillSpec[]; active_skills: string[] }
  | { type: "skill_activated"; op_id: string; skill: SkillSpec; active_skills: string[] }
  | { type: "skill_deactivated"; op_id: string; name: string; active_skills: string[] }
  | { type: "session_reset"; op_id: string }
  | {
      type: "undo_completed";
      op_id: string;
      checkpoint_id: number;
      restored_files: string[];
      removed_files: string[];
    }
  | {
      type: "plan_updated";
      op_id: string;
      step: number | null;
      explanation: string | null;
      items: PlanItem[];
      from_tool: boolean;
    }
  | {
      type: "error";
      op_id: string | null;
      code: string;
      message: string;
    }
  | { type: "shutdown_ack"; op_id: string };

const EVENT_TYPES: ReadonlyArray<ProtocolEvent["type"]> = [
  "session_ready",
  "permission_mode_changed",
  "plan_mode_changed",
  "model_changed",
  "sandbox_changed",
  "session_locked",
  "session_deleted",
  "state_snapshot",
  "turn_started",
  "step_started",
  "model_delta",
  "model_output",
  "approval_required",
  "approval_resolved",
  "tool_started",
  "tool_finished",
  "tool_output_delta",
  "subagent_progress",
  "hook_executed",
  "compaction_started",
  "compaction_completed",
  "turn_completed",
  "history_snapshot",
  "tools_list",
  "skills_list",
  "skill_activated",
  "skill_deactivated",
  "session_reset",
  "undo_completed",
  "plan_updated",
  "error",
  "shutdown_ack",
];

export interface OpResponse {
  ok: boolean;
  op_id: string;
}

export class SessionLockedError extends Error {
  readonly sessionId: string;
  readonly lockedBy: string;

  constructor(sessionId: string, lockedBy: string) {
    super(`Session ${sessionId} is locked by ${lockedBy}`);
    this.name = "SessionLockedError";
    this.sessionId = sessionId;
    this.lockedBy = lockedBy;
  }
}

export function subscribeSessionEvents(
  sessionId: string,
  clientId: string,
  onEvent: (event: ProtocolEvent) => void,
  onStatus: (connected: boolean) => void
): EventSource {
  const params = new URLSearchParams({
    session_id: sessionId,
    client_id: clientId,
  });
  const source = new EventSource(`/events?${params.toString()}`);

  source.onopen = () => onStatus(true);
  source.onerror = () => onStatus(false);

  for (const eventName of EVENT_TYPES) {
    source.addEventListener(eventName, (raw) => {
      const msg = raw as MessageEvent<string>;
      try {
        const parsed = JSON.parse(msg.data) as ProtocolEvent;
        onEvent(parsed);
      } catch (err) {
        console.error("Failed to parse SSE event", eventName, err);
      }
    });
  }

  return source;
}

async function parseErrorOrThrow(res: Response): Promise<never> {
  const text = await res.text();
  let parsed: {
    error?: string;
    session_id?: string;
    locked_by?: string;
  } | null = null;
  try {
    parsed = JSON.parse(text) as {
      error?: string;
      session_id?: string;
      locked_by?: string;
    };
  } catch {
    // Non-JSON error body; fall back to raw text below.
  }

  if (parsed) {
    if (res.status === 423 || parsed.error === "session_locked") {
      throw new SessionLockedError(
        parsed.session_id ?? "unknown",
        parsed.locked_by ?? "another client"
      );
    }
    throw new Error(parsed.error ?? `HTTP ${res.status}`);
  }
  throw new Error(text || `HTTP ${res.status}`);
}

export async function fetchState(): Promise<StateSnapshot> {
  const res = await fetch("/state");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as StateSnapshot;
}

export async function openWorkspace(
  path: string,
  clientId: string
): Promise<{ workspace: WorkspaceSnapshot; session: SessionInfo }> {
  const res = await fetch("/workspaces", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ path, client_id: clientId }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as {
    workspace: WorkspaceSnapshot;
    session: SessionInfo;
  };
}

export async function createSession(
  workspaceId: string,
  title?: string
): Promise<SessionInfo> {
  const res = await fetch("/sessions", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ workspace_id: workspaceId, title: title ?? "" }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = (await res.json()) as { session: SessionInfo };
  return data.session;
}

export async function releaseSession(
  sessionId: string,
  clientId: string
): Promise<void> {
  await fetch("/sessions/release", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
    keepalive: true,
  });
}

export async function takeoverSession(
  sessionId: string,
  clientId: string
): Promise<SessionInfo> {
  const res = await fetch("/sessions/takeover", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = (await res.json()) as { session: SessionInfo };
  return data.session;
}

export async function deleteSession(
  sessionId: string,
  clientId: string
): Promise<string> {
  const res = await fetch("/sessions/delete", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = (await res.json()) as { deleted: string };
  return data.deleted;
}

export interface ThreadSnapshot {
  id: string;
  name: string;
  kind: "session" | "background_task";
  state: string;
  alive: boolean;
  pending_ops: number;
  completed_turns: number;
  started_at_ms: number;
  last_activity_ms: number;
  restart_count: number;
  op_id?: string;
  step?: number;
  approval_id?: string;
  error?: string;
}

export async function fetchThreads(): Promise<ThreadSnapshot[]> {
  const res = await fetch("/threads");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = (await res.json()) as { threads: ThreadSnapshot[] };
  return data.threads;
}

export async function interruptSession(
  sessionId: string,
  clientId: string
): Promise<void> {
  const res = await fetch("/sessions/interrupt", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}

export async function restartSession(
  sessionId: string,
  clientId: string
): Promise<SessionInfo> {
  const res = await fetch("/sessions/restart", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = (await res.json()) as { session: SessionInfo };
  return data.session;
}

export async function fetchSkills(
  sessionId: string
): Promise<{ skills: SkillSpec[]; active_skills: string[] }> {
  const params = new URLSearchParams({ session_id: sessionId });
  const res = await fetch(`/skills?${params.toString()}`);
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as { skills: SkillSpec[]; active_skills: string[] };
}

export async function useSkill(
  sessionId: string,
  clientId: string,
  name: string
): Promise<void> {
  const res = await fetch("/skills/use", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, name }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}

export async function dropSkill(
  sessionId: string,
  clientId: string,
  name: string
): Promise<void> {
  const res = await fetch("/skills/drop", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, name }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}

export async function setPermissionMode(
  sessionId: string,
  clientId: string,
  mode: PermissionMode
): Promise<void> {
  const res = await fetch("/permissions", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, mode }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}

export async function runTodoCommand(
  sessionId: string,
  clientId: string,
  command: string
): Promise<OpResponse> {
  const res = await fetch("/todos", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, command }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as OpResponse;
}

export async function setPlanItems(
  sessionId: string,
  clientId: string,
  items: PlanItem[],
  explanation?: string | null
): Promise<OpResponse> {
  const res = await fetch("/todos", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      explanation: explanation ?? "",
      items,
    }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as OpResponse;
}

export async function setSandboxPolicy(
  sessionId: string,
  clientId: string,
  mode?: SandboxMode,
  network?: NetworkAccess
): Promise<void> {
  const res = await fetch("/sandbox", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      mode: mode ?? "",
      network: network ?? "",
    }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}

export async function resolveApproval(
  sessionId: string,
  clientId: string,
  approvalId: string,
  decision: ApprovalDecision
): Promise<void> {
  const res = await fetch("/approvals", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      approval_id: approvalId,
      decision,
    }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}

export async function requestHistory(
  sessionId: string,
  clientId: string
): Promise<void> {
  const params = new URLSearchParams({
    session_id: sessionId,
    client_id: clientId,
  });
  const res = await fetch(`/history?${params.toString()}`);
  if (!res.ok && res.status !== 423) {
    await parseErrorOrThrow(res);
  }
}

export async function sendPrompt(
  sessionId: string,
  clientId: string,
  input: string
): Promise<OpResponse> {
  const res = await fetch("/prompt", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      input,
    }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as OpResponse;
}

export async function resetSession(
  sessionId: string,
  clientId: string
): Promise<OpResponse> {
  const res = await fetch("/reset", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as OpResponse;
}

export async function compactSession(
  sessionId: string,
  clientId: string,
  keepRecentTurns?: number,
  focus?: string
): Promise<OpResponse> {
  const res = await fetch("/sessions/compact", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      keep_recent_turns: keepRecentTurns ?? null,
      focus: focus ?? "",
    }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as OpResponse;
}

export async function fetchProviders(): Promise<ProviderDescriptor[]> {
  const data = await fetchProvidersState();
  return data.providers;
}

export async function fetchProvidersState(): Promise<ProvidersState> {
  const res = await fetch("/providers");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as ProvidersState;
}

export async function saveProviderConfig(
  payload: ProviderUpsertPayload
): Promise<{ provider: ProviderDescriptor | null; state: ProvidersState }> {
  const res = await fetch("/providers", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as {
    provider: ProviderDescriptor | null;
    state: ProvidersState;
  };
}

export async function deleteProviderConfig(
  id: string
): Promise<{ removed: boolean; state: ProvidersState }> {
  const res = await fetch("/providers/delete", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as { removed: boolean; state: ProvidersState };
}

export async function testProviderConnection(
  payload: ProviderTestPayload
): Promise<{ ok: boolean; message: string }> {
  const res = await fetch("/providers/test", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as { ok: boolean; message: string };
}

export async function switchModel(
  sessionId: string,
  clientId: string,
  provider: string,
  model?: string
): Promise<OpResponse> {
  const res = await fetch("/model", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      provider,
      model: model ?? "",
    }),
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return (await res.json()) as OpResponse;
}
