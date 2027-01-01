// ../../Desktop/athena/web/src/commands.ts
var SLASH_COMMANDS = [
  {
    name: "help",
    usage: "/help",
    description: "List available slash commands",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "api",
    usage: "/api",
    description: "Open API & custom model endpoint configuration modal (aliases: /apikey, /providers)",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "model",
    usage: "/model [provider] [model]",
    description: "Show or switch active LLM provider/model (alias: /m)",
    takesArgs: true,
    needsLock: true
  },
  {
    name: "perm",
    usage: "/perm [never|necessary|always]",
    description: "Show or set tool approval policy",
    takesArgs: true,
    needsLock: true
  },
  {
    name: "plan",
    usage: "/plan <on|off>",
    description: "Toggle read-only Plan Mode (blocks all mutating/sensitive tools)",
    takesArgs: true,
    needsLock: true
  },
  {
    name: "todo",
    usage: "/todo [add <text>|start <#>|done <#>|cancel <#>|rm <#>|clear]",
    description: "Open or manage the session task plan checklist (aliases: /todos, /tasks)",
    takesArgs: true,
    needsLock: false
  },
  {
    name: "sandbox",
    usage: "/sandbox [ro|ws|off] [net:<denied|localhost|allowed>]",
    description: "Show or set OS sandbox (macOS Seatbelt / Linux bwrap) & network policy (alias: /sb)",
    takesArgs: true,
    needsLock: true
  },
  {
    name: "new",
    usage: "/new [title]",
    description: "Create a new session in current workspace",
    takesArgs: true,
    needsLock: false
  },
  {
    name: "session",
    usage: "/session <id>",
    description: "Switch to another session (alias: /s)",
    takesArgs: true,
    needsLock: false
  },
  {
    name: "takeover",
    usage: "/takeover",
    description: "Take over control of the current locked session",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "delete",
    usage: "/delete [session_id]",
    description: "Delete a session and its stored history (aliases: /del, /rm)",
    takesArgs: true,
    needsLock: false
  },
  {
    name: "open",
    usage: "/open <folder>",
    description: "Open a local folder as workspace (alias: /ws)",
    takesArgs: true,
    needsLock: false
  },
  {
    name: "tools",
    usage: "/tools",
    description: "Show registered tools and risk level",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "skills",
    usage: "/skills",
    description: "List workspace & global SKILL.md capabilities",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "skill",
    usage: "/skill <name | off <name> | clear>",
    description: "Pin or unpin a SKILL.md in current session (alias: /sk)",
    takesArgs: true,
    needsLock: true
  },
  {
    name: "threads",
    usage: "/threads",
    description: "Inspect supervised worker threads and states (alias: /ps)",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "stop",
    usage: "/stop",
    description: "Interrupt active turn or approval wait (alias: /abort)",
    takesArgs: false,
    needsLock: true
  },
  {
    name: "restart",
    usage: "/restart",
    description: "Restart current session worker thread from disk history",
    takesArgs: false,
    needsLock: true
  },
  {
    name: "history",
    usage: "/history",
    description: "Reload conversation history from session",
    takesArgs: false,
    needsLock: true
  },
  {
    name: "compact",
    usage: "/compact [keep_turns] [focus]",
    description: "Summarize older turns while keeping recent N turns",
    takesArgs: true,
    needsLock: true
  },
  {
    name: "reset",
    usage: "/reset",
    description: "Reset current session conversation",
    takesArgs: false,
    needsLock: true
  },
  {
    name: "clear",
    usage: "/clear",
    description: "Clear timeline display locally",
    takesArgs: false,
    needsLock: false
  },
  {
    name: "theme",
    usage: "/theme <white-purple|ivory-gold|nocturne|olive-bronze>",
    description: "Switch UI color theme",
    takesArgs: true,
    needsLock: false
  }
];
var COMMAND_ALIASES = {
  h: "help",
  "?": "help",
  s: "session",
  ws: "open",
  p: "perm",
  m: "model",
  apikey: "api",
  provider: "api",
  providers: "api",
  del: "delete",
  rm: "delete",
  ps: "threads",
  abort: "stop",
  sk: "skill",
  sb: "sandbox",
  todos: "todo",
  tasks: "todo",
  checklist: "todo"
};
function parseSlashCommand(raw) {
  const trimmed = raw.trim();
  if (!trimmed.startsWith("/")) {
    return null;
  }
  const withoutSlash = trimmed.slice(1);
  const spaceIdx = withoutSlash.search(/\s/);
  const rawName = (spaceIdx === -1 ? withoutSlash : withoutSlash.slice(0, spaceIdx)).toLowerCase();
  const args = spaceIdx === -1 ? "" : withoutSlash.slice(spaceIdx).trim();
  const canonical = COMMAND_ALIASES[rawName] ?? rawName;
  const def = SLASH_COMMANDS.find((c) => c.name === canonical);
  return { name: canonical, args, def };
}
function filterSlashCommands(raw) {
  if (!raw.startsWith("/") || raw.includes(`
`)) {
    return [];
  }
  const body = raw.slice(1);
  if (/\s/.test(body)) {
    return [];
  }
  const query = body.toLowerCase();
  return SLASH_COMMANDS.filter((cmd) => cmd.name.startsWith(query) || cmd.description.toLowerCase().includes(query));
}
function parsePermissionArg(raw) {
  switch (raw.trim().toLowerCase()) {
    case "never":
    case "none":
    case "off":
      return "never";
    case "when_necessary":
    case "necessary":
    case "needed":
    case "auto":
      return "when_necessary";
    case "always":
    case "all":
      return "always";
    default:
      return null;
  }
}
function parseThemeArg(raw) {
  switch (raw.trim().toLowerCase()) {
    case "white-purple":
    case "purple":
    case "白紫":
      return "white-purple";
    case "ivory-gold":
    case "gold":
    case "白金":
      return "ivory-gold";
    case "nocturne":
    case "dark":
    case "night":
    case "暗夜紫":
      return "nocturne";
    case "olive-bronze":
    case "olive":
    case "bronze":
    case "橄榄铜":
      return "olive-bronze";
    default:
      return null;
  }
}
function parseSandboxArgs(raw) {
  let mode;
  let network;
  for (const tok of raw.trim().split(/\s+/)) {
    if (!tok) {
      continue;
    }
    const lower = tok.toLowerCase();
    if (lower.startsWith("net:")) {
      const net = parseNetworkArg(lower.slice(4));
      if (!net) {
        return null;
      }
      network = net;
      continue;
    }
    const m = parseSandboxModeArg(lower);
    if (m) {
      if (mode !== undefined) {
        return null;
      }
      mode = m;
      continue;
    }
    const n = parseBareNetworkArg(lower);
    if (n) {
      if (network !== undefined) {
        return null;
      }
      network = n;
      continue;
    }
    return null;
  }
  if (!mode && !network) {
    return null;
  }
  return { mode, network };
}
function parseSandboxModeArg(raw) {
  switch (raw) {
    case "ro":
    case "read_only":
    case "read-only":
    case "readonly":
      return "read_only";
    case "ws":
    case "workspace":
    case "workspace_write":
    case "workspace-write":
      return "workspace_write";
    case "off":
    case "full":
    case "full_access":
    case "full-access":
    case "bypass":
      return "full_access";
    default:
      return null;
  }
}
function parseBareNetworkArg(raw) {
  switch (raw) {
    case "denied":
    case "deny":
    case "none":
      return "denied";
    case "localhost":
    case "localhost_only":
    case "local":
      return "localhost";
    case "allowed":
    case "allow":
      return "allowed";
    default:
      return null;
  }
}
function parseNetworkArg(raw) {
  switch (raw) {
    case "denied":
    case "deny":
    case "off":
    case "none":
      return "denied";
    case "localhost":
    case "localhost_only":
    case "local":
      return "localhost";
    case "allowed":
    case "allow":
    case "on":
      return "allowed";
    default:
      return null;
  }
}
function parseCompactArgs(raw) {
  const trimmed = raw.trim();
  if (!trimmed) {
    return {};
  }
  const match = trimmed.match(/^(\d+)(?:\s+([\s\S]+))?$/);
  if (match) {
    const keepRecentTurns = Number.parseInt(match[1] ?? "", 10);
    const focus = match[2]?.trim() || undefined;
    return { keepRecentTurns, focus };
  }
  return { focus: trimmed };
}
// geometric vector icons
var ATHENA_SNOWFLAKE_SVG = `
  <g transform="translate(16 16)">
    <polygon points="0,-2.7 2.34,-1.35 2.34,1.35 0,2.7 -2.34,1.35 -2.34,-1.35" fill="currentColor" fill-opacity="0.12" />
    <g>
      <path d="M0 -2.7V-13M-3.1 -11.4 0 -9.2l3.1 -2.2M-2.2 -7.7 0 -6l2.2 -1.7" />
    </g>
    <g transform="rotate(60)">
      <path d="M0 -2.7V-13M-3.1 -11.4 0 -9.2l3.1 -2.2M-2.2 -7.7 0 -6l2.2 -1.7" />
    </g>
    <g transform="rotate(120)">
      <path d="M0 -2.7V-13M-3.1 -11.4 0 -9.2l3.1 -2.2M-2.2 -7.7 0 -6l2.2 -1.7" />
    </g>
    <g transform="rotate(180)">
      <path d="M0 -2.7V-13M-3.1 -11.4 0 -9.2l3.1 -2.2M-2.2 -7.7 0 -6l2.2 -1.7" />
    </g>
    <g transform="rotate(240)">
      <path d="M0 -2.7V-13M-3.1 -11.4 0 -9.2l3.1 -2.2M-2.2 -7.7 0 -6l2.2 -1.7" />
    </g>
    <g transform="rotate(300)">
      <path d="M0 -2.7V-13M-3.1 -11.4 0 -9.2l3.1 -2.2M-2.2 -7.7 0 -6l2.2 -1.7" />
    </g>
  </g>
`;
var VECTOR_ICONS = {
  folder: `<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2.2h7.5A2.5 2.5 0 0 1 21 9.7v7.8a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5z" />`,
  chat: `<path d="M4.5 6.8A2.8 2.8 0 0 1 7.3 4h9.4a2.8 2.8 0 0 1 2.8 2.8v6.4a2.8 2.8 0 0 1-2.8 2.8H11l-4.2 3.4a.5.5 0 0 1-.8-.4V16h-.7a2.8 2.8 0 0 1-2.8-2.8z" transform="translate(1 0)" />`,
  lock: `<rect x="5" y="10.5" width="14" height="9.5" rx="2.5" /><path d="M8.5 10.5V7.8a3.5 3.5 0 1 1 7 0v2.7" />`,
  unlock: `<rect x="5" y="10.5" width="14" height="9.5" rx="2.5" /><path d="M8.5 10.5V7.8a3.5 3.5 0 0 1 6.4-2" />`,
  thread: `<circle cx="12" cy="12" r="7.5" opacity="0.3" /><path d="M12 4.5a7.5 7.5 0 0 1 7.5 7.5M12 19.5a7.5 7.5 0 0 1-7.5-7.5" /><circle cx="12" cy="12" r="2" />`,
  shield: `<path d="M12 3.2 19.2 6v5.4c0 4.6-3.1 7.8-7.2 9.4-4.1-1.6-7.2-4.8-7.2-9.4V6z" />`,
  guard: `<path d="M12 3.2 19.2 6v5.4c0 4.6-3.1 7.8-7.2 9.4-4.1-1.6-7.2-4.8-7.2-9.4V6z" /><path d="m9.2 12 1.9 1.9 3.7-3.8" />`,
  bolt: `<polygon points="13.2,2.8 5.8,13 11.4,13 10.8,21.2 18.2,11 12.6,11" />`,
  file: `<path d="M6.5 3.5h7.2L18 7.8v10.7a2 2 0 0 1-2 2H6.5a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2z" /><path d="M13.5 3.5v4.5H18" />`,
  quill: `<path d="m14.8 4.8 4.4 4.4-9.8 9.8-4.7 1 1-4.7z" /><path d="m12.8 6.8 4.4 4.4" />`,
  clock: `<circle cx="12" cy="12" r="8.2" /><path d="M12 7.5v4.8l3.2 1.8" />`,
  wave: `<path d="M3 12c2-4 4-4 6 0s4 4 6 0 4-4 6 0" />`,
  user: `<circle cx="12" cy="8.2" r="3.6" /><path d="M5.2 19.5c.8-3.4 3.4-5.2 6.8-5.2s6 1.8 6.8 5.2" />`,
  check: `<path d="m5.5 12.4 4.2 4.2 8.8-9.2" />`,
  cross: `<path d="M6.5 6.5 17.5 17.5M17.5 6.5 6.5 17.5" />`,
  send: `<path d="M12 19.5V5.2" /><path d="m6.2 10.8 5.8-5.8 5.8 5.8" />`,
  reset: `<path d="M5.5 10.5a7 7 0 1 1 .8 6" /><path d="M5.5 5.8v4.7h4.7" />`,
  search: `<circle cx="10.8" cy="10.8" r="6" /><path d="m15.3 15.3 4.2 4.2" />`,
  terminal: `<rect x="3.5" y="4.8" width="17" height="14.4" rx="2.6" /><path d="m7.6 10 2.6 2.2-2.6 2.2M12.2 14.5h4" />`,
  stop: `<rect x="6.5" y="6.5" width="11" height="11" rx="2.5" fill="currentColor" fill-opacity="0.16" />`,
  theme: `<circle cx="12" cy="12" r="4" /><path d="M12 3v2.2M12 18.8V21M3 12h2.2M18.8 12H21M5.6 5.6l1.6 1.6M16.8 16.8l1.6 1.6M18.4 5.6l-1.6 1.6M7.2 16.8l-1.6 1.6" />`
};
function createPixelIcon(name, size = 16) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("shape-rendering", "geometricPrecision");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("px-icon");
  if (name === "athena") {
    svg.setAttribute("viewBox", "0 0 32 32");
    svg.setAttribute("stroke-width", "1.75");
    svg.classList.add("geo-mark");
    svg.innerHTML = ATHENA_SNOWFLAKE_SVG;
  } else {
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("stroke-width", "1.85");
    svg.innerHTML = VECTOR_ICONS[name] ?? VECTOR_ICONS.thread;
  }
  return svg;
}
function iconForTool(toolName) {
  switch (toolName) {
    case "list_files":
    case "find_files":
      return "folder";
    case "grep_files":
    case "memory_search":
    case "lsp_definition":
    case "lsp_references":
    case "lsp_hover":
    case "lsp_symbols":
      return "search";
    case "lsp_diagnostics":
      return "guard";
    case "read_file":
    case "memory_read":
    case "read_skill":
      return "file";
    case "write_file":
    case "edit_file":
    case "edit_file_hunks":
      return "quill";
    case "delete_file":
      return "cross";
    case "update_plan":
      return "check";
    case "run_command":
    case "start_terminal":
    case "read_terminal":
    case "write_terminal":
    case "stop_terminal":
    case "list_terminals":
      return "terminal";
    case "spawn_subagent":
    case "spawn_worker":
      return "bolt";
    case "current_time":
    case "unix_time":
      return "clock";
    case "echo":
      return "wave";
    default:
      return "thread";
  }
}

// ../../Desktop/athena/web/src/protocol.ts
var EVENT_TYPES = [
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
  "shutdown_ack"
];

class SessionLockedError extends Error {
  sessionId;
  lockedBy;
  constructor(sessionId, lockedBy) {
    super(`Session ${sessionId} is locked by ${lockedBy}`);
    this.name = "SessionLockedError";
    this.sessionId = sessionId;
    this.lockedBy = lockedBy;
  }
}
function subscribeSessionEvents(sessionId, clientId, onEvent, onStatus) {
  const params = new URLSearchParams({
    session_id: sessionId,
    client_id: clientId
  });
  const source = new EventSource(`/events?${params.toString()}`);
  source.onopen = () => onStatus(true);
  source.onerror = () => onStatus(false);
  for (const eventName of EVENT_TYPES) {
    source.addEventListener(eventName, (raw) => {
      const msg = raw;
      try {
        const parsed = JSON.parse(msg.data);
        onEvent(parsed);
      } catch (err) {
        console.error("Failed to parse SSE event", eventName, err);
      }
    });
  }
  return source;
}
async function parseErrorOrThrow(res) {
  const text = await res.text();
  let parsed = null;
  try {
    parsed = JSON.parse(text);
  } catch {}
  if (parsed) {
    if (res.status === 423 || parsed.error === "session_locked") {
      throw new SessionLockedError(parsed.session_id ?? "unknown", parsed.locked_by ?? "another client");
    }
    throw new Error(parsed.error ?? `HTTP ${res.status}`);
  }
  throw new Error(text || `HTTP ${res.status}`);
}
async function fetchState() {
  const res = await fetch("/state");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function openWorkspace(path, clientId) {
  const res = await fetch("/workspaces", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ path, client_id: clientId })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function createSession(workspaceId, title) {
  const res = await fetch("/sessions", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ workspace_id: workspaceId, title: title ?? "" })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = await res.json();
  return data.session;
}
async function releaseSession(sessionId, clientId) {
  await fetch("/sessions/release", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId }),
    keepalive: true
  });
}
async function takeoverSession(sessionId, clientId) {
  const res = await fetch("/sessions/takeover", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = await res.json();
  return data.session;
}
async function deleteSession(sessionId, clientId) {
  const res = await fetch("/sessions/delete", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = await res.json();
  return data.deleted;
}
async function fetchThreads() {
  const res = await fetch("/threads");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = await res.json();
  return data.threads;
}
async function interruptSession(sessionId, clientId) {
  const res = await fetch("/sessions/interrupt", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}
async function restartSession(sessionId, clientId) {
  const res = await fetch("/sessions/restart", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = await res.json();
  return data.session;
}
async function fetchSkills(sessionId) {
  const params = new URLSearchParams({ session_id: sessionId });
  const res = await fetch(`/skills?${params.toString()}`);
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function useSkill(sessionId, clientId, name) {
  const res = await fetch("/skills/use", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, name })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}
async function dropSkill(sessionId, clientId, name) {
  const res = await fetch("/skills/drop", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, name })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}
async function setPermissionMode(sessionId, clientId, mode) {
  const res = await fetch("/permissions", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, mode })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}
async function runTodoCommand(sessionId, clientId, command) {
  const res = await fetch("/todos", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId, command })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function setPlanItems(sessionId, clientId, items, explanation) {
  const res = await fetch("/todos", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      explanation: explanation ?? "",
      items
    })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function setSandboxPolicy(sessionId, clientId, mode, network) {
  const res = await fetch("/sandbox", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      mode: mode ?? "",
      network: network ?? ""
    })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}
async function resolveApproval(sessionId, clientId, approvalId, decision) {
  const res = await fetch("/approvals", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      approval_id: approvalId,
      decision
    })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
}
async function requestHistory(sessionId, clientId) {
  const params = new URLSearchParams({
    session_id: sessionId,
    client_id: clientId
  });
  const res = await fetch(`/history?${params.toString()}`);
  if (!res.ok && res.status !== 423) {
    await parseErrorOrThrow(res);
  }
}
async function sendPrompt(sessionId, clientId, input) {
  const res = await fetch("/prompt", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      input
    })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function resetSession(sessionId, clientId) {
  const res = await fetch("/reset", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId, client_id: clientId })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function compactSession(sessionId, clientId, keepRecentTurns, focus) {
  const res = await fetch("/sessions/compact", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      keep_recent_turns: keepRecentTurns ?? null,
      focus: focus ?? ""
    })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function fetchProviders() {
  const data = await fetchProvidersState();
  return data.providers;
}
async function fetchProvidersState() {
  const res = await fetch("/providers");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function saveProviderConfig(payload) {
  const res = await fetch("/providers", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload)
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function deleteProviderConfig(id) {
  const res = await fetch("/providers/delete", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function testProviderConnection(payload) {
  const res = await fetch("/providers/test", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload)
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}
async function switchModel(sessionId, clientId, provider, model) {
  const res = await fetch("/model", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: sessionId,
      client_id: clientId,
      provider,
      model: model ?? ""
    })
  });
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  return await res.json();
}

// ../../Desktop/athena/web/src/app.ts
var API_PRESETS = [
  { id: "openrouter", name: "OpenRouter", protocol: "chat_completions", base_url: "https://openrouter.ai/api/v1", default_model: "anthropic/claude-sonnet-4", context_window: 200000 },
  { id: "siliconflow", name: "SiliconFlow", protocol: "chat_completions", base_url: "https://api.siliconflow.cn/v1", default_model: "deepseek-ai/DeepSeek-V3", context_window: 128000 },
  { id: "moonshot", name: "Moonshot / Kimi", protocol: "chat_completions", base_url: "https://api.moonshot.cn/v1", default_model: "kimi-k2-0711-preview", context_window: 128000 },
  { id: "zhipu", name: "Zhipu GLM", protocol: "chat_completions", base_url: "https://open.bigmodel.cn/api/paas/v4", default_model: "glm-4.5", context_window: 128000 },
  { id: "qwen", name: "Qwen DashScope", protocol: "chat_completions", base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1", default_model: "qwen-max", context_window: 128000 },
  { id: "gemini", name: "Gemini (OpenAI)", protocol: "chat_completions", base_url: "https://generativelanguage.googleapis.com/v1beta/openai", default_model: "gemini-2.5-pro", context_window: 1000000 },
  { id: "groq", name: "Groq", protocol: "chat_completions", base_url: "https://api.groq.com/openai/v1", default_model: "llama-3.3-70b-versatile", context_window: 128000 },
  { id: "claude-relay", name: "Claude Relay", protocol: "anthropic_messages", base_url: "https://api.anthropic.com", default_model: "claude-sonnet-4-6", context_window: 200000 },
  { id: "local-vllm", name: "Local vLLM", protocol: "chat_completions", base_url: "http://127.0.0.1:8000/v1", default_model: "default", context_window: 65536 },
  { id: "deepseek", name: "DeepSeek", protocol: "chat_completions", base_url: "https://api.deepseek.com/v1", default_model: "deepseek-chat", context_window: 128000 },
  { id: "openai", name: "OpenAI", protocol: "chat_completions", base_url: "https://api.openai.com/v1", default_model: "gpt-4.1", context_window: 128000 },
  { id: "ollama", name: "Ollama", protocol: "ollama", base_url: "http://127.0.0.1:11434", default_model: "qwen3:8b", context_window: 32768 }
];
var CLIENT_STORAGE_KEY = "athena_tab_client_id";
var SESSION_STORAGE_KEY = "athena_tab_session_id";
var THEME_STORAGE_KEY = "athena_ui_theme";
var THEME_ORDER = ["white-purple", "ivory-gold", "nocturne", "olive-bronze"];
function getOrCreateClientId() {
  const existing = window.sessionStorage.getItem(CLIENT_STORAGE_KEY);
  if (existing) {
    return existing;
  }
  const suffix = typeof crypto.randomUUID === "function" ? crypto.randomUUID().slice(0, 8) : Math.random().toString(36).slice(2, 10);
  const id = `tab-${suffix}`;
  window.sessionStorage.setItem(CLIENT_STORAGE_KEY, id);
  return id;
}
var clientId = getOrCreateClientId();
var statusDot = requireEl("status-dot");
var statusText = requireEl("status-text");
var clientBadge = requireEl("client-badge");
var workspacePathEl = requireEl("workspace-path");
var sessionMeta = requireEl("session-meta");
var sessionMetaSub = requireEl("session-meta-sub");
var threadMeta = requireEl("thread-meta");
var presencePill = requireEl("presence-pill");
var todoBtn = requireEl("todo-btn");
var todoLabel = requireEl("todo-label");
var planBtn = requireEl("plan-btn");
var planLabel = requireEl("plan-label");
var themeBtn = requireEl("theme-btn");
var themeLabel = requireEl("theme-label");
var workspaceListEl = requireEl("workspace-list");
var sessionListEl = requireEl("session-list");
var workspaceForm = requireEl("workspace-form");
var workspaceInput = requireEl("workspace-input");
var workspaceErrorEl = requireEl("workspace-error");
var newSessionBtn = requireEl("new-session-btn");
var lockBanner = requireEl("lock-banner");
var lockReason = requireEl("lock-reason");
var lockNewSessionBtn = requireEl("lock-new-session-btn");
var lockTakeoverBtn = requireEl("lock-takeover-btn");
var todoDock = requireEl("todo-dock");
var todoProgressBadge = requireEl("todo-progress-badge");
var todoExplanationEl = requireEl("todo-explanation");
var todoProgressFill = requireEl("todo-progress-fill");
var todoListEl = requireEl("todo-list");
var todoClearBtn = requireEl("todo-clear-btn");
var todoHideBtn = requireEl("todo-hide-btn");
var todoAddForm = requireEl("todo-add-form");
var todoAddInput = requireEl("todo-add-input");
var timeline = requireEl("timeline");
var emptyState = requireEl("empty-state");
var slashMenu = requireEl("slash-menu");
var form = requireEl("prompt-form");
var inputEl = requireEl("prompt-input");
var stopBtn = requireEl("stop-btn");
var sendBtn = requireEl("send-btn");
var apiModal = requireEl("api-modal");
var apiCloseBtn = requireEl("api-close-btn");
var apiNewBtn = requireEl("api-new-btn");
var apiProviderListEl = requireEl("api-provider-list");
var apiPresetsEl = requireEl("api-presets");
var apiForm = requireEl("api-form");
var apiIdInput = requireEl("api-id");
var apiNameInput = requireEl("api-name");
var apiProtocolSelect = requireEl("api-protocol");
var apiModelInput = requireEl("api-model");
var apiBaseUrlInput = requireEl("api-base-url");
var apiKeyInput = requireEl("api-key");
var apiKeyToggleBtn = requireEl("api-key-toggle");
var apiClearKeyWrap = requireEl("api-clear-key-wrap");
var apiClearKeyCheck = requireEl("api-clear-key");
var apiContextWindowInput = requireEl("api-context-window");
var apiApplyNowCheck = requireEl("api-apply-now");
var apiSetDefaultCheck = requireEl("api-set-default");
var apiFeedbackEl = requireEl("api-feedback");
var apiTestBtn = requireEl("api-test-btn");
var apiSaveBtn = requireEl("api-save-btn");
var workspaces = [];
var sessions = [];
var currentTools = [];
var cachedProviders = [];
var cachedDefaultProvider = null;
var selectedApiId = null;
var activeWorkspaceId = "ws-1";
var activeSessionId = window.sessionStorage.getItem(SESSION_STORAGE_KEY) ?? "sess-1";
var activeSource = null;
var lockedByOther = null;
var currentPermissionMode = "when_necessary";
var currentPlanMode = false;
var currentPlanItems = [];
var currentPlanExplanation = null;
var todoDockOpen = false;
var currentSandboxMode = "workspace_write";
var currentNetworkAccess = "denied";
var currentProvider = "demo";
var currentModel = "demo";
var currentActiveSkills = [];
var submittingPrompt = false;
var switchGen = 0;
var slashMatches = [];
var slashSelectedIdx = 0;
var activeTurnOps = new Set;
var turns = new Map;
var approvals = new Map;
var pendingPrompts = new Map;
clientBadge.textContent = clientId;
function requireEl(id) {
  const el = document.getElementById(id);
  if (!el) {
    throw new Error(`Missing element #${id}`);
  }
  return el;
}
function hydrateStaticIcons() {
  for (const slot of document.querySelectorAll("[data-icon]")) {
    const name = slot.dataset.icon;
    const size = Number(slot.dataset.iconSize ?? "16");
    if (name) {
      slot.replaceChildren(createPixelIcon(name, size));
    }
  }
}
function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  window.localStorage.setItem(THEME_STORAGE_KEY, theme);
  themeLabel.textContent = theme.toUpperCase();
}
function updatePlanUi() {
  planBtn.classList.toggle("is-active", currentPlanMode);
  planLabel.textContent = currentPlanMode ? "PLAN ON" : "PLAN OFF";
  form.classList.toggle("is-plan", currentPlanMode);
  if (lockedByOther === null) {
    inputEl.placeholder = currentPlanMode
      ? "Plan Mode active (read-only) — ask Athena to explore or design a plan..."
      : "Message Athena or type /help for commands... (Enter to send, Shift+Enter newline)";
  }
  updateSubbarMeta();
}
function nextPlanStatus(status) {
  if (status === "pending") {
    return "in_progress";
  }
  if (status === "in_progress") {
    return "completed";
  }
  return "pending";
}
function statusPillLabel(status) {
  switch (status) {
    case "in_progress":
      return "DOING";
    case "completed":
      return "DONE";
    case "cancelled":
      return "SKIP";
    default:
      return "TODO";
  }
}
function renderTodoUi() {
  const total = currentPlanItems.length;
  const completed = currentPlanItems.filter((i) => i.status === "completed").length;
  const active = currentPlanItems.filter((i) => i.status === "in_progress").length;
  const cancelled = currentPlanItems.filter((i) => i.status === "cancelled").length;
  const pct = total === 0 ? 0 : Math.round((completed + cancelled) / total * 100);
  todoLabel.textContent = total === 0 ? "TODO" : `TODO ${completed}/${total}`;
  todoBtn.classList.toggle("is-active", todoDockOpen || total > 0);
  todoDock.hidden = !todoDockOpen;
  todoProgressBadge.textContent = active > 0 ? `${completed}/${total} · ${active} active` : `${completed}/${total}`;
  todoExplanationEl.textContent = currentPlanExplanation ?? "";
  todoExplanationEl.title = currentPlanExplanation ?? "";
  todoProgressFill.style.width = `${pct}%`;
  todoClearBtn.disabled = total === 0;
  todoListEl.replaceChildren();
  if (total === 0) {
    const empty = document.createElement("li");
    empty.className = "todo-item";
    const span = document.createElement("span");
    span.className = "todo-item-text";
    span.style.color = "var(--muted)";
    span.textContent = "No tasks yet — add one below or ask Athena to plan multi-step work.";
    empty.appendChild(span);
    todoListEl.appendChild(empty);
    return;
  }
  currentPlanItems.forEach((item, idx) => {
    const li = document.createElement("li");
    li.className = `todo-item is-${item.status}`;
    const statusBtn = document.createElement("button");
    statusBtn.type = "button";
    statusBtn.className = `todo-status-btn todo-status-${item.status}`;
    statusBtn.textContent = statusPillLabel(item.status);
    statusBtn.title = `Click to cycle status (current: ${item.status})`;
    statusBtn.addEventListener("click", () => {
      if (lockedByOther !== null) {
        appendNoticeCard("SESSION LOCKED", `Cannot modify tasks while ${lockedByOther} owns [${activeSessionId}].`, true);
        return;
      }
      const nextItems = currentPlanItems.map((it, i) => i === idx ? { ...it, status: nextPlanStatus(it.status) } : it);
      setPlanItems(activeSessionId, clientId, nextItems, currentPlanExplanation).catch((err) => {
        appendNoticeCard("TODO ERROR", err instanceof Error ? err.message : String(err), true);
      });
    });
    const body = document.createElement("span");
    body.className = "todo-item-text";
    body.textContent = item.content;
    if (item.note && item.note.trim().length > 0) {
      const noteEl = document.createElement("span");
      noteEl.className = "todo-item-note";
      noteEl.textContent = `(${item.note.trim()})`;
      body.appendChild(noteEl);
    }
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "todo-del-btn";
    delBtn.title = "Remove task";
    delBtn.textContent = "×";
    delBtn.addEventListener("click", () => {
      if (lockedByOther !== null) {
        appendNoticeCard("SESSION LOCKED", `Cannot remove tasks while ${lockedByOther} owns [${activeSessionId}].`, true);
        return;
      }
      const nextItems = currentPlanItems.filter((_, i) => i !== idx);
      setPlanItems(activeSessionId, clientId, nextItems, currentPlanExplanation).catch((err) => {
        appendNoticeCard("TODO ERROR", err instanceof Error ? err.message : String(err), true);
      });
    });
    li.append(statusBtn, body, delBtn);
    todoListEl.appendChild(li);
  });
}
function setConnected(connected) {
  if (lockedByOther) {
    statusDot.dataset.state = "locked";
    statusText.textContent = "LOCKED";
    return;
  }
  statusDot.dataset.state = connected ? "online" : "offline";
  statusText.textContent = connected ? "ONLINE" : "SYNC...";
}
function makeMetaChip(text, extraClass) {
  const chip = document.createElement("span");
  chip.className = extraClass ? `meta-chip ${extraClass}` : "meta-chip";
  chip.textContent = text;
  return chip;
}
function updateSubbarMeta() {
  const sbShort = currentSandboxMode === "read_only" ? "ro" : currentSandboxMode === "workspace_write" ? "ws" : "off";
  const modelChip = makeMetaChip(`${currentProvider}:${currentModel}`, "meta-chip-clickable");
  modelChip.title = "Open API & model settings (/api)";
  modelChip.addEventListener("click", () => {
    void openApiModal(currentProvider);
  });
  const chips = [
    modelChip,
    makeMetaChip(`perm: ${currentPermissionMode}`),
    makeMetaChip(`sb: ${sbShort}/${currentNetworkAccess}`),
    makeMetaChip(`${currentTools.length} tools`)
  ];
  if (currentActiveSkills.length > 0) {
    chips.push(makeMetaChip(`${currentActiveSkills.length} skill${currentActiveSkills.length === 1 ? "" : "s"}`));
  }
  if (currentPlanMode) {
    chips.push(makeMetaChip("PLAN READ-ONLY", "meta-chip-plan"));
  }
  sessionMetaSub.replaceChildren(...chips);
}
function updateLockUi() {
  const isLocked = lockedByOther !== null;
  lockBanner.hidden = !isLocked;
  if (isLocked) {
    lockReason.textContent = `Session [${activeSessionId}] is owned by ${lockedByOther}. Use /takeover, /new, /session <id>, or click TAKEOVER.`;
    statusDot.dataset.state = "locked";
    statusText.textContent = "LOCKED";
    inputEl.placeholder = "Session locked — use /takeover, /new, /session <id>, /theme, or /help...";
  } else {
    inputEl.placeholder = currentPlanMode
      ? "Plan Mode active (read-only) — ask Athena to explore or design a plan..."
      : "Message Athena or type /help for commands... (Enter to send, Shift+Enter newline)";
    const open = activeSource?.readyState === EventSource.OPEN;
    statusDot.dataset.state = open ? "online" : "offline";
    statusText.textContent = open ? "ONLINE" : "SYNC...";
  }
  updateSubmitState();
}
function updateSubmitState() {
  const busy = activeTurnOps.size > 0;
  sendBtn.disabled = submittingPrompt || busy;
  stopBtn.hidden = !busy || lockedByOther !== null;
}
function autoResizeComposer() {
  inputEl.style.height = "auto";
  const nextHeight = Math.min(Math.max(inputEl.scrollHeight, 24), 180);
  inputEl.style.height = `${nextHeight}px`;
}
function renderSidebar() {
  const activeSession = sessions.find((s) => s.id === activeSessionId);
  if (activeSession) {
    activeWorkspaceId = activeSession.workspace_id;
    currentPermissionMode = activeSession.permission_mode;
    currentProvider = activeSession.provider;
    currentModel = activeSession.model;
    currentTools = activeSession.tools;
    currentActiveSkills = activeSession.active_skills ?? [];
    currentSandboxMode = activeSession.sandbox_mode ?? "workspace_write";
    currentNetworkAccess = activeSession.network_access ?? "denied";
    updateSubbarMeta();
    sessionMeta.textContent = `${activeSession.title} [${activeSession.id}]`;
    threadMeta.replaceChildren(createPixelIcon("thread", 12), document.createTextNode(activeSession.thread_name));
    const activeOps = activeSession.locked_by ? 1 : 0;
    const watchers = activeSession.observer_count ?? 0;
    const presenceLabel = watchers > 0 ? `${activeOps} active · ${watchers} watching` : `${activeOps} active`;
    presencePill.classList.toggle("has-watchers", watchers > 0);
    presencePill.replaceChildren(createPixelIcon("user", 12), document.createTextNode(presenceLabel));
  }
  const activeWs = workspaces.find((w) => w.id === activeWorkspaceId);
  if (activeWs) {
    workspacePathEl.textContent = activeWs.path;
    workspacePathEl.title = activeWs.path;
  }
  workspaceListEl.replaceChildren();
  for (const ws of workspaces) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `nav-item${ws.id === activeWorkspaceId ? " is-active" : ""}`;
    btn.title = ws.path;
    const head = document.createElement("div");
    head.className = "nav-head";
    head.append(createPixelIcon("folder", 14));
    const title = document.createElement("span");
    title.className = "nav-title";
    title.textContent = ws.name;
    head.append(title);
    const sub = document.createElement("span");
    sub.className = "nav-sub";
    sub.textContent = ws.path;
    btn.append(head, sub);
    btn.addEventListener("click", () => {
      activeWorkspaceId = ws.id;
      const firstSess = sessions.find((s) => s.workspace_id === ws.id);
      if (firstSess) {
        switchToSession(firstSess.id);
      } else {
        renderSidebar();
      }
    });
    workspaceListEl.appendChild(btn);
  }
  sessionListEl.replaceChildren();
  const wsSessions = sessions.filter((s) => s.workspace_id === activeWorkspaceId);
  for (const sess of wsSessions) {
    const item = document.createElement("div");
    item.className = `nav-item session-item${sess.id === activeSessionId ? " is-active" : ""}`;
    item.role = "button";
    item.tabIndex = 0;
    const top = document.createElement("div");
    top.className = "session-row";
    const head = document.createElement("div");
    head.className = "nav-head";
    head.append(createPixelIcon("chat", 14));
    const title = document.createElement("span");
    title.className = "nav-title";
    title.textContent = sess.title;
    head.append(title);
    const actions = document.createElement("div");
    actions.className = "session-row-actions";
    const pill = document.createElement("span");
    if (sess.locked_by === clientId) {
      pill.className = "lock-pill lock-mine";
      pill.append(createPixelIcon("unlock", 11), document.createTextNode("MINE"));
    } else if (sess.locked_by) {
      pill.className = "lock-pill lock-busy";
      pill.append(createPixelIcon("lock", 11), document.createTextNode("LOCKED"));
    } else {
      pill.className = "lock-pill lock-free";
      pill.append(createPixelIcon("unlock", 11), document.createTextNode("FREE"));
    }
    const delBtn = document.createElement("button");
    delBtn.type = "button";
    delBtn.className = "session-del-btn";
    delBtn.title = `Delete ${sess.id} (/delete ${sess.id})`;
    delBtn.textContent = "×";
    delBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      handleDeleteSession(sess.id);
    });
    actions.append(pill, delBtn);
    top.append(head, actions);
    const sub = document.createElement("span");
    sub.className = "nav-sub";
    sub.textContent = `${sess.id} · ${sess.provider}:${sess.model}${sess.observer_count > 0 ? ` · +${sess.observer_count}` : ""}`;
    item.append(top, sub);
    item.addEventListener("click", () => {
      if (sess.id !== activeSessionId) {
        switchToSession(sess.id);
      }
    });
    item.addEventListener("keydown", (ev) => {
      if ((ev.key === "Enter" || ev.key === " ") && sess.id !== activeSessionId) {
        ev.preventDefault();
        switchToSession(sess.id);
      }
    });
    sessionListEl.appendChild(item);
  }
}
function clearTimeline() {
  turns.clear();
  approvals.clear();
  pendingPrompts.clear();
  activeTurnOps.clear();
  timeline.replaceChildren(emptyState);
  emptyState.hidden = false;
  updateSubmitState();
}
function appendNoticeCard(title, body, isError = false) {
  emptyState.hidden = true;
  const card = document.createElement("article");
  card.className = `notice-card${isError ? " notice-error" : ""}`;
  const header = document.createElement("div");
  header.className = "notice-head";
  header.append(createPixelIcon(isError ? "cross" : "athena", 14));
  const heading = document.createElement("strong");
  heading.textContent = title;
  header.append(heading);
  const pre = document.createElement("pre");
  pre.className = "notice-body";
  pre.textContent = body;
  card.append(header, pre);
  timeline.appendChild(card);
  scrollToBottom();
}
function ensureTurnCard(opId, initialPrompt) {
  const existing = turns.get(opId);
  if (existing) {
    return existing;
  }
  emptyState.hidden = true;
  const root = document.createElement("article");
  root.className = "turn-card is-running";
  root.dataset.opId = opId;
  const userRow = document.createElement("div");
  userRow.className = "turn-user";
  const userTag = document.createElement("span");
  userTag.className = "role-tag";
  userTag.append(createPixelIcon("user", 13), document.createTextNode("YOU"));
  const userPrompt = document.createElement("p");
  userPrompt.className = "user-text";
  userPrompt.textContent = initialPrompt ?? pendingPrompts.get(opId) ?? "(prompt)";
  userRow.append(userTag, userPrompt);
  const approvalsEl = document.createElement("div");
  approvalsEl.className = "turn-approvals";
  const activityBox = document.createElement("details");
  activityBox.className = "activity-box";
  activityBox.open = false;
  activityBox.hidden = true;
  const activitySummary = document.createElement("summary");
  activitySummary.className = "activity-summary";
  const activityLabelEl = document.createElement("span");
  activityLabelEl.className = "activity-label";
  activityLabelEl.textContent = "Activity";
  const activityChevron = document.createElement("span");
  activityChevron.className = "activity-chevron";
  activityChevron.setAttribute("aria-hidden", "true");
  activityChevron.textContent = "▸";
  activitySummary.append(createPixelIcon("thread", 13), activityLabelEl, activityChevron);
  const stepsEl = document.createElement("div");
  stepsEl.className = "turn-steps";
  activityBox.append(activitySummary, stepsEl);
  const assistantRow = document.createElement("div");
  assistantRow.className = "turn-assistant";
  const assistantHeader = document.createElement("div");
  assistantHeader.className = "assistant-header";
  const assistantTag = document.createElement("span");
  assistantTag.className = "role-tag role-agent";
  assistantTag.append(createPixelIcon("athena", 15), document.createTextNode("ATHENA"));
  const statusEl = document.createElement("span");
  statusEl.className = "turn-status";
  statusEl.textContent = "RUNNING";
  assistantHeader.append(assistantTag, statusEl);
  const replyEl = document.createElement("div");
  replyEl.className = "assistant-reply";
  assistantRow.append(assistantHeader, replyEl);
  root.append(userRow, approvalsEl, activityBox, assistantRow);
  timeline.appendChild(root);
  const card = {
    opId,
    root,
    approvalsEl,
    activityBox,
    activityLabelEl,
    activityCount: 0,
    stepsEl,
    replyEl,
    statusEl,
    reasoningBoxes: new Map(),
    streamedText: "",
    streamedReasoning: new Map(),
    renderRaf: null
  };
  turns.set(opId, card);
  scrollToBottom();
  return card;
}
function copyTextToClipboard(text, btn) {
  const markCopied = () => {
    btn.textContent = "COPIED";
    window.setTimeout(() => {
      btn.textContent = "COPY";
    }, 1400);
  };
  if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
    navigator.clipboard.writeText(text).then(markCopied).catch(() => {
      fallbackCopyText(text, markCopied);
    });
    return;
  }
  fallbackCopyText(text, markCopied);
}
function fallbackCopyText(text, onDone) {
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.style.position = "fixed";
  ta.style.opacity = "0";
  document.body.appendChild(ta);
  ta.select();
  try {
    document.execCommand("copy");
    onDone();
  } catch {} finally {
    document.body.removeChild(ta);
  }
}
function appendInlineMarkdown(parent, text) {
  let i = 0;
  let plain = "";
  const flushPlain = () => {
    if (plain.length > 0) {
      parent.appendChild(document.createTextNode(plain));
      plain = "";
    }
  };
  while (i < text.length) {
    if (text[i] === "`") {
      const end = text.indexOf("`", i + 1);
      if (end !== -1 && end > i + 1) {
        flushPlain();
        const code = document.createElement("code");
        code.className = "md-code-inline";
        code.textContent = text.slice(i + 1, end);
        parent.appendChild(code);
        i = end + 1;
        continue;
      }
    }
    if (text.startsWith("**", i)) {
      const end = text.indexOf("**", i + 2);
      if (end !== -1 && end > i + 2) {
        flushPlain();
        const strong = document.createElement("strong");
        strong.textContent = text.slice(i + 2, end);
        parent.appendChild(strong);
        i = end + 2;
        continue;
      }
    }
    if (text[i] === "[") {
      const closeBracket = text.indexOf("]", i + 1);
      if (closeBracket !== -1 && text[closeBracket + 1] === "(") {
        const closeParen = text.indexOf(")", closeBracket + 2);
        if (closeParen !== -1) {
          const label = text.slice(i + 1, closeBracket);
          const href = text.slice(closeBracket + 2, closeParen).trim();
          if (href.startsWith("https://") || href.startsWith("http://")) {
            flushPlain();
            const link = document.createElement("a");
            link.className = "md-link";
            link.href = href;
            link.target = "_blank";
            link.rel = "noopener noreferrer";
            link.textContent = label || href;
            parent.appendChild(link);
            i = closeParen + 1;
            continue;
          }
        }
      }
    }
    plain += text[i];
    i += 1;
  }
  flushPlain();
}
function makeCodeBlock(lang, codeText) {
  const wrap = document.createElement("div");
  wrap.className = "md-code-wrap";
  const head = document.createElement("div");
  head.className = "md-code-head";
  const langEl = document.createElement("span");
  langEl.textContent = lang || "code";
  const copyBtn = document.createElement("button");
  copyBtn.type = "button";
  copyBtn.className = "md-copy-btn";
  copyBtn.textContent = "COPY";
  copyBtn.addEventListener("click", () => {
    copyTextToClipboard(codeText, copyBtn);
  });
  head.append(langEl, copyBtn);
  const pre = document.createElement("pre");
  const code = document.createElement("code");
  code.textContent = codeText;
  pre.appendChild(code);
  wrap.append(head, pre);
  return wrap;
}
function renderMarkdown(container, raw) {
  const frag = document.createDocumentFragment();
  if (!raw) {
    container.replaceChildren();
    return;
  }
  const lines = raw.replace(/\r\n?/g, "\n").split("\n");
  let idx = 0;
  let paraLines = [];
  const flushParagraph = () => {
    if (paraLines.length === 0) {
      return;
    }
    const p = document.createElement("p");
    p.className = "md-p";
    paraLines.forEach((line, lineIdx) => {
      if (lineIdx > 0) {
        p.appendChild(document.createElement("br"));
      }
      appendInlineMarkdown(p, line);
    });
    frag.appendChild(p);
    paraLines = [];
  };
  while (idx < lines.length) {
    const line = lines[idx] ?? "";
    const trimmed = line.trim();
    if (trimmed.startsWith("```")) {
      flushParagraph();
      const lang = trimmed.slice(3).trim();
      const codeLines = [];
      idx += 1;
      while (idx < lines.length && !(lines[idx] ?? "").trim().startsWith("```")) {
        codeLines.push(lines[idx] ?? "");
        idx += 1;
      }
      if (idx < lines.length) {
        idx += 1;
      }
      frag.appendChild(makeCodeBlock(lang, codeLines.join("\n")));
      continue;
    }
    if (trimmed.length === 0) {
      flushParagraph();
      idx += 1;
      continue;
    }
    if (trimmed === "---" || trimmed === "***") {
      flushParagraph();
      const hr = document.createElement("hr");
      hr.className = "md-hr";
      frag.appendChild(hr);
      idx += 1;
      continue;
    }
    const headingMatch = line.match(/^(#{1,4})\s+(.+)$/);
    if (headingMatch) {
      flushParagraph();
      const level = headingMatch[1]?.length ?? 2;
      const h = document.createElement(`h${level}`);
      h.className = `md-h${level}`;
      appendInlineMarkdown(h, headingMatch[2] ?? "");
      frag.appendChild(h);
      idx += 1;
      continue;
    }
    if (trimmed.startsWith("> ")) {
      flushParagraph();
      const bq = document.createElement("blockquote");
      bq.className = "md-blockquote";
      const quoteLines = [];
      while (idx < lines.length && (lines[idx] ?? "").trim().startsWith("> ")) {
        quoteLines.push((lines[idx] ?? "").trim().slice(2));
        idx += 1;
      }
      appendInlineMarkdown(bq, quoteLines.join(" "));
      frag.appendChild(bq);
      continue;
    }
    if (/^[-*]\s+/.test(trimmed)) {
      flushParagraph();
      const ul = document.createElement("ul");
      ul.className = "md-ul";
      while (idx < lines.length && /^[-*]\s+/.test((lines[idx] ?? "").trim())) {
        const li = document.createElement("li");
        appendInlineMarkdown(li, (lines[idx] ?? "").trim().replace(/^[-*]\s+/, ""));
        ul.appendChild(li);
        idx += 1;
      }
      frag.appendChild(ul);
      continue;
    }
    if (/^\d+\.\s+/.test(trimmed)) {
      flushParagraph();
      const ol = document.createElement("ol");
      ol.className = "md-ol";
      while (idx < lines.length && /^\d+\.\s+/.test((lines[idx] ?? "").trim())) {
        const li = document.createElement("li");
        appendInlineMarkdown(li, (lines[idx] ?? "").trim().replace(/^\d+\.\s+/, ""));
        ol.appendChild(li);
        idx += 1;
      }
      frag.appendChild(ol);
      continue;
    }
    paraLines.push(line);
    idx += 1;
  }
  flushParagraph();
  container.replaceChildren(frag);
}
function scheduleStreamRender(card) {
  if (card.renderRaf !== null) {
    return;
  }
  card.renderRaf = window.requestAnimationFrame(() => {
    card.renderRaf = null;
    renderMarkdown(card.replyEl, card.streamedText);
    scrollToBottom();
  });
}
function touchActivity(card, latestLabel, increment = true) {
  card.activityBox.hidden = false;
  if (increment) {
    card.activityCount += 1;
  }
  const unit = card.activityCount === 1 ? "step" : "steps";
  card.activityLabelEl.textContent = latestLabel ? `Activity · ${card.activityCount} ${unit} · ${latestLabel}` : `Activity · ${card.activityCount} ${unit}`;
}
function ensureReasoningBox(card, step, openByDefault, labelText) {
  const existing = card.reasoningBoxes.get(step);
  if (existing) {
    if (labelText) {
      existing.summaryLabel.textContent = labelText;
    }
    return existing;
  }
  const details = document.createElement("details");
  details.className = "reasoning-box";
  details.open = openByDefault;
  const summary = document.createElement("summary");
  summary.className = "reasoning-summary";
  const summaryLabel = document.createElement("span");
  summaryLabel.textContent = labelText ?? `STEP ${step} · THOUGHT PROCESS`;
  summary.append(createPixelIcon("thread", 12), summaryLabel);
  const body = document.createElement("pre");
  body.className = "reasoning-body";
  details.append(summary, body);
  card.stepsEl.appendChild(details);
  touchActivity(card, labelText ?? `STEP ${step} · THOUGHT PROCESS`);
  const box = { details, summaryLabel, body };
  card.reasoningBoxes.set(step, box);
  scrollToBottom();
  return box;
}
function appendStepLine(card, iconName, label, body, kind) {
  const line = document.createElement("div");
  line.className = `step-line step-${kind}`;
  const badge = document.createElement("span");
  badge.className = "step-label";
  badge.append(createPixelIcon(iconName, 13), document.createTextNode(label));
  const code = document.createElement("code");
  code.textContent = body;
  line.append(badge, code);
  card.stepsEl.appendChild(line);
  touchActivity(card, label);
  scrollToBottom();
}
function appendCommandOutputDelta(card, step, callId, stream, chunk) {
  const existing = Array.from(card.stepsEl.children).find((el) => el.dataset?.cmdStream === callId);
  let pre;
  if (existing) {
    pre = existing.querySelector("pre");
    touchActivity(card, `STEP ${step} · LIVE OUTPUT (${stream})`, false);
  } else {
    const wrap = document.createElement("div");
    wrap.className = "step-line step-info";
    wrap.dataset.cmdStream = callId;
    const badge = document.createElement("span");
    badge.className = "step-label";
    badge.append(createPixelIcon("terminal", 13), document.createTextNode(`STEP ${step} · LIVE OUTPUT (${stream})`));
    pre = document.createElement("pre");
    pre.style.margin = "4px 0 0 0";
    pre.style.maxHeight = "240px";
    pre.style.overflow = "auto";
    pre.style.whiteSpace = "pre-wrap";
    pre.style.fontSize = "12px";
    wrap.append(badge, pre);
    card.stepsEl.appendChild(wrap);
    touchActivity(card, `STEP ${step} · LIVE OUTPUT (${stream})`);
  }
  pre.textContent = (pre.textContent ?? "") + chunk;
  pre.scrollTop = pre.scrollHeight;
  scrollToBottom();
}
function appendApprovalCard(card, approvalId, step, toolName, args, reason) {
  const box = document.createElement("div");
  box.className = "approval-box";
  const header = document.createElement("div");
  header.className = "approval-head";
  const titleWrap = document.createElement("div");
  titleWrap.className = "approval-title";
  titleWrap.append(createPixelIcon("shield", 15));
  const title = document.createElement("strong");
  title.textContent = `STEP ${step} · PERMISSION REQUIRED: ${toolName}`;
  titleWrap.append(title);
  const badgeEl = document.createElement("span");
  badgeEl.className = "approval-badge approval-pending";
  badgeEl.textContent = "PENDING";
  header.append(titleWrap, badgeEl);
  const reasonEl = document.createElement("div");
  reasonEl.className = "approval-reason";
  reasonEl.textContent = reason;
  const argsEl = document.createElement("pre");
  argsEl.className = "approval-args";
  argsEl.textContent = args || "(no args)";
  const actions = document.createElement("div");
  actions.className = "approval-actions";
  const allowBtn = document.createElement("button");
  allowBtn.type = "button";
  allowBtn.className = "btn-allow";
  allowBtn.append(createPixelIcon("check", 13), document.createTextNode("ALLOW"));
  const allowSessionBtn = document.createElement("button");
  allowSessionBtn.type = "button";
  allowSessionBtn.className = "btn-allow";
  allowSessionBtn.append(createPixelIcon("shield", 13), document.createTextNode("ALLOW SESSION"));
  const denyBtn = document.createElement("button");
  denyBtn.type = "button";
  denyBtn.className = "btn-deny";
  denyBtn.append(createPixelIcon("cross", 13), document.createTextNode("DENY"));
  const sendDecision = async (decision) => {
    allowBtn.disabled = true;
    allowSessionBtn.disabled = true;
    denyBtn.disabled = true;
    badgeEl.textContent = "SENDING...";
    try {
      await resolveApproval(activeSessionId, clientId, approvalId, decision);
    } catch (err) {
      badgeEl.textContent = err instanceof Error ? err.message : "FAILED";
      allowBtn.disabled = false;
      allowSessionBtn.disabled = false;
      denyBtn.disabled = false;
    }
  };
  allowBtn.addEventListener("click", () => void sendDecision("allow"));
  allowSessionBtn.addEventListener("click", () => void sendDecision("allow_session"));
  denyBtn.addEventListener("click", () => void sendDecision("deny"));
  actions.append(allowBtn, allowSessionBtn, denyBtn);
  box.append(header, reasonEl, argsEl, actions);
  card.approvalsEl.appendChild(box);
  approvals.set(approvalId, { root: box, badgeEl, allowBtn, allowSessionBtn, denyBtn });
  scrollToBottom();
}
function renderHistorySnapshot(messages, entries) {
  const normalizedEntries = entries && entries.length > 0 ? entries : messages.map((message, idx) => ({
    seq: idx + 1,
    timestamp_ms: 0,
    provider: "",
    model: "",
    kind: "message",
    message
  }));
  const hasRenderable = normalizedEntries.some((e) => e.kind !== "message" || e.message.role !== "system");
  if (!hasRenderable) {
    currentPlanItems = [];
    currentPlanExplanation = null;
    todoDockOpen = false;
    renderTodoUi();
    clearTimeline();
    return;
  }
  clearTimeline();
  let currentCard = null;
  let histIdx = 0;
  let restoredPlan = false;
  let restoredTodoItems = [];
  let restoredTodoExplanation = null;
  for (const entry of normalizedEntries) {
    if (entry.kind === "plan_update") {
      restoredTodoItems = entry.items ?? [];
      restoredTodoExplanation = entry.explanation ?? null;
      continue;
    }
    if (entry.kind === "model_switch") {
      appendNoticeCard("MODEL SWITCHED", `${entry.from_provider}:${entry.from_model} -> ${entry.to_provider}:${entry.to_model}`);
      continue;
    }
    if (entry.kind === "permission_change") {
      appendNoticeCard("PERMISSION UPDATED", `Permission mode set to: ${entry.mode}`);
      continue;
    }
    if (entry.kind === "plan_mode_change") {
      restoredPlan = entry.enabled;
      appendNoticeCard(entry.enabled ? "PLAN MODE ON" : "PLAN MODE OFF", entry.enabled ? "Read-only planning active: all mutating/sensitive tools are blocked until /plan off." : "Normal execution resumed.");
      continue;
    }
    if (entry.kind === "sandbox_change") {
      appendNoticeCard("SANDBOX UPDATED", `Mode: ${entry.mode} | Network: ${entry.network}`);
      continue;
    }
    if (entry.kind === "skill_change") {
      appendNoticeCard(entry.active ? "SKILL PINNED" : "SKILL UNPINNED", `${entry.active ? "Pinned" : "Unpinned"} skill: ${entry.name}`);
      continue;
    }
    if (entry.kind === "compaction") {
      const mode = entry.used_fallback ? "fallback" : `${entry.compacted_by_provider}:${entry.compacted_by_model}`;
      appendNoticeCard(`CONTEXT COMPACTED · ~${entry.tokens_before} -> ~${entry.tokens_after} TOKENS [${mode}]`, entry.summary);
      continue;
    }
    if (entry.kind !== "message") {
      continue;
    }
    const msg = entry.message;
    if (msg.role === "system") {
      continue;
    }
    if (msg.role === "user") {
      histIdx += 1;
      currentCard = ensureTurnCard(`hist_${histIdx}`, msg.content);
      currentCard.root.classList.remove("is-running");
      currentCard.statusEl.textContent = entry.provider && entry.model ? `${entry.provider}:${entry.model} · RESTORED` : "RESTORED";
    } else if (msg.role === "assistant" && currentCard) {
      if (msg.reasoning && msg.reasoning.trim().length > 0) {
        const box = ensureReasoningBox(currentCard, currentCard.reasoningBoxes.size + 1, false, "THOUGHT PROCESS");
        box.body.textContent = msg.reasoning;
      }
      for (const call of msg.tool_calls) {
        appendStepLine(currentCard, iconForTool(call.name), `${call.name}`, call.args || "(no args)", "info");
      }
      if (msg.tool_calls.length === 0) {
        renderMarkdown(currentCard.replyEl, msg.content);
      }
    } else if (msg.role === "tool" && currentCard) {
      appendStepLine(currentCard, "check", `${msg.tool_name ?? "result"}`, msg.content, "ok");
    }
  }
  currentPlanMode = restoredPlan;
  currentPlanItems = restoredTodoItems;
  currentPlanExplanation = restoredTodoExplanation;
  if (restoredTodoItems.some((i) => i.status === "pending" || i.status === "in_progress")) {
    todoDockOpen = true;
  }
  renderTodoUi();
  updatePlanUi();
}
function scrollToBottom() {
  timeline.scrollTop = timeline.scrollHeight;
}
function renderSlashMenu() {
  slashMatches = filterSlashCommands(inputEl.value);
  if (slashMatches.length === 0) {
    slashMenu.hidden = true;
    slashMenu.replaceChildren();
    slashSelectedIdx = 0;
    return;
  }
  if (slashSelectedIdx >= slashMatches.length) {
    slashSelectedIdx = 0;
  }
  slashMenu.replaceChildren();
  slashMatches.forEach((cmd, idx) => {
    const item = document.createElement("button");
    item.type = "button";
    item.className = `slash-item${idx === slashSelectedIdx ? " is-selected" : ""}`;
    item.role = "option";
    const usage = document.createElement("code");
    usage.className = "slash-usage";
    usage.textContent = cmd.usage;
    const desc = document.createElement("span");
    desc.className = "slash-desc";
    desc.textContent = cmd.description;
    item.append(usage, desc);
    item.addEventListener("mousedown", (e) => {
      e.preventDefault();
      applySlashCompletion(cmd);
    });
    slashMenu.appendChild(item);
  });
  slashMenu.hidden = false;
}
function hideSlashMenu() {
  slashMatches = [];
  slashSelectedIdx = 0;
  slashMenu.hidden = true;
}
function applySlashCompletion(cmd) {
  inputEl.value = cmd.takesArgs ? `/${cmd.name} ` : `/${cmd.name}`;
  hideSlashMenu();
  autoResizeComposer();
  inputEl.focus();
}
async function sendPlanToggle(enabled) {
  const res = await fetch("/plan", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      session_id: activeSessionId,
      client_id: clientId,
      enabled: enabled ? "on" : "off"
    })
  });
  if (!res.ok) {
    appendNoticeCard("PLAN MODE ERROR", `Failed to toggle plan mode (HTTP ${res.status})`, true);
  }
}
function setApiFeedback(text, isError = false) {
  if (!text) {
    apiFeedbackEl.hidden = true;
    apiFeedbackEl.textContent = "";
    apiFeedbackEl.className = "api-feedback";
    return;
  }
  apiFeedbackEl.hidden = false;
  apiFeedbackEl.textContent = text;
  apiFeedbackEl.className = `api-feedback ${isError ? "is-err" : "is-ok"}`;
}
function populateApiForm(desc) {
  if (!desc) {
    selectedApiId = null;
    apiIdInput.readOnly = false;
    apiIdInput.value = "";
    apiNameInput.value = "";
    apiProtocolSelect.value = "chat_completions";
    apiBaseUrlInput.value = "";
    apiModelInput.value = "";
    apiKeyInput.value = "";
    apiKeyInput.placeholder = "sk-...";
    apiClearKeyWrap.hidden = true;
    apiClearKeyCheck.checked = false;
    apiContextWindowInput.value = "";
    apiSetDefaultCheck.checked = false;
    renderApiProviderCards();
    return;
  }
  selectedApiId = desc.id;
  const isBuiltin = !desc.is_custom;
  apiIdInput.readOnly = isBuiltin;
  apiIdInput.value = desc.id;
  apiNameInput.value = desc.name;
  apiProtocolSelect.value = desc.protocol === "anthropic_messages" || desc.protocol === "ollama" ? desc.protocol : "chat_completions";
  apiBaseUrlInput.value = desc.base_url ?? "";
  apiModelInput.value = desc.default_model ?? "";
  apiKeyInput.value = "";
  apiKeyInput.placeholder = desc.key_hint ? `Keep stored (${desc.key_hint}) or enter new key` : "sk-...";
  apiClearKeyWrap.hidden = !(desc.key_hint && desc.key_hint.length > 0);
  apiClearKeyCheck.checked = false;
  apiContextWindowInput.value = desc.context_window ? String(desc.context_window) : "";
  apiSetDefaultCheck.checked = cachedDefaultProvider === desc.id;
  renderApiProviderCards();
}
function applyApiPreset(preset) {
  selectedApiId = preset.id;
  const existing = cachedProviders.find((p) => p.id === preset.id);
  apiIdInput.readOnly = existing ? !existing.is_custom : false;
  apiIdInput.value = preset.id;
  apiNameInput.value = preset.name;
  apiProtocolSelect.value = preset.protocol;
  apiBaseUrlInput.value = preset.base_url;
  apiModelInput.value = preset.default_model;
  apiContextWindowInput.value = String(preset.context_window);
  apiClearKeyCheck.checked = false;
  if (existing?.key_hint) {
    apiKeyInput.placeholder = `Keep stored (${existing.key_hint}) or enter new key`;
    apiClearKeyWrap.hidden = false;
  } else {
    apiKeyInput.placeholder = "sk-...";
    apiClearKeyWrap.hidden = true;
  }
  setApiFeedback(`Loaded '${preset.name}' preset. Enter your API key and click SAVE API.`);
  renderApiProviderCards();
  apiKeyInput.focus();
}
function renderApiPresets() {
  apiPresetsEl.replaceChildren();
  for (const preset of API_PRESETS) {
    const chip = document.createElement("button");
    chip.type = "button";
    chip.className = "preset-chip";
    chip.textContent = preset.name;
    chip.addEventListener("click", () => applyApiPreset(preset));
    apiPresetsEl.appendChild(chip);
  }
}
function renderApiProviderCards() {
  apiProviderListEl.replaceChildren();
  for (const desc of cachedProviders) {
    if (desc.id === "demo") {
      continue;
    }
    const card = document.createElement("div");
    card.className = `api-provider-card${selectedApiId === desc.id ? " is-selected" : ""}`;
    card.addEventListener("click", () => {
      setApiFeedback(null);
      populateApiForm(desc);
    });
    const top = document.createElement("div");
    top.className = "api-card-top";
    const title = document.createElement("span");
    title.className = "api-card-title";
    title.textContent = `${desc.name} (${desc.id})`;
    const badge = document.createElement("span");
    badge.className = `api-badge ${desc.configured ? "api-badge-ready" : "api-badge-missing"}`;
    badge.textContent = desc.configured ? "READY" : "NEEDS KEY";
    top.append(title, badge);
    const meta = document.createElement("div");
    meta.className = "api-card-meta";
    const protoShort = desc.protocol === "anthropic_messages" ? "Anthropic" : desc.protocol === "ollama" ? "Ollama" : "OpenAI-compat";
    const keyTag = desc.key_hint ? ` · ${desc.key_hint}` : "";
    const defTag = cachedDefaultProvider === desc.id ? " · default" : "";
    meta.textContent = `${protoShort} · ${desc.default_model || "(no model)"}${keyTag}${defTag}`;
    const actions = document.createElement("div");
    actions.className = "api-card-actions";
    if (desc.configured) {
      const useBtn = document.createElement("button");
      useBtn.type = "button";
      useBtn.className = "btn-mini";
      useBtn.textContent = currentProvider === desc.id ? "ACTIVE" : "USE";
      useBtn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        if (lockedByOther !== null) {
          setApiFeedback(`Session locked by ${lockedByOther}; release or takeover to switch active model.`, true);
          return;
        }
        switchModel(activeSessionId, clientId, desc.id, desc.default_model || undefined).then(() => {
          setApiFeedback(`Switched active session to ${desc.id}:${desc.default_model || "default"}.`);
          closeApiModal();
        }).catch((err) => {
          setApiFeedback(err instanceof Error ? err.message : String(err), true);
        });
      });
      actions.appendChild(useBtn);
    }
    if (desc.is_custom || desc.source === "saved") {
      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "btn-mini";
      delBtn.textContent = desc.is_custom ? "DELETE" : "RESET";
      delBtn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        handleDeleteProvider(desc);
      });
      actions.appendChild(delBtn);
    }
    card.append(top, meta);
    if (actions.childElementCount > 0) {
      card.appendChild(actions);
    }
    apiProviderListEl.appendChild(card);
  }
}
async function refreshApiProviders(focusId) {
  const st = await fetchProvidersState();
  cachedProviders = st.providers;
  cachedDefaultProvider = st.default_provider;
  const target = (focusId && cachedProviders.find((p) => p.id === focusId && p.id !== "demo")) || cachedProviders.find((p) => p.id === selectedApiId && p.id !== "demo") || cachedProviders.find((p) => p.id === currentProvider && p.id !== "demo") || cachedProviders.find((p) => p.id !== "demo");
  populateApiForm(target);
}
async function openApiModal(focusId) {
  setApiFeedback(null);
  renderApiPresets();
  apiApplyNowCheck.checked = lockedByOther === null;
  apiModal.hidden = false;
  try {
    await refreshApiProviders(focusId);
  } catch (err) {
    setApiFeedback(err instanceof Error ? err.message : String(err), true);
  }
}
function closeApiModal() {
  apiModal.hidden = true;
  inputEl.focus();
}
async function handleDeleteProvider(desc) {
  try {
    const res = await deleteProviderConfig(desc.id);
    cachedProviders = res.state.providers;
    cachedDefaultProvider = res.state.default_provider;
    setApiFeedback(desc.is_custom ? `Deleted custom API '${desc.id}'.` : `Reset '${desc.id}' overrides back to environment/defaults.`);
    const next = cachedProviders.find((p) => p.id !== "demo");
    populateApiForm(next);
  } catch (err) {
    setApiFeedback(err instanceof Error ? err.message : String(err), true);
  }
}
async function handleTestProvider() {
  apiTestBtn.disabled = true;
  setApiFeedback("Testing connection...");
  try {
    const res = await testProviderConnection({
      id: apiIdInput.value.trim(),
      protocol: apiProtocolSelect.value,
      base_url: apiBaseUrlInput.value.trim(),
      api_key: apiKeyInput.value.trim() || undefined
    });
    setApiFeedback(res.message);
  } catch (err) {
    setApiFeedback(err instanceof Error ? err.message : String(err), true);
  } finally {
    apiTestBtn.disabled = false;
  }
}
async function handleSaveProvider() {
  apiSaveBtn.disabled = true;
  setApiFeedback(null);
  try {
    const cwRaw = apiContextWindowInput.value.trim();
    const parsedCw = cwRaw ? Number.parseInt(cwRaw, 10) : null;
    if (cwRaw && (!Number.isFinite(parsedCw) || (parsedCw ?? 0) < 1024)) {
      setApiFeedback("Context window must be at least 1024 tokens.", true);
      return;
    }
    const modelStr = apiModelInput.value.trim();
    const res = await saveProviderConfig({
      id: apiIdInput.value.trim(),
      name: apiNameInput.value.trim(),
      protocol: apiProtocolSelect.value,
      base_url: apiBaseUrlInput.value.trim(),
      api_key: apiKeyInput.value.trim() || undefined,
      clear_key: apiClearKeyCheck.checked,
      default_model: modelStr,
      context_window: parsedCw,
      set_default: apiSetDefaultCheck.checked
    });
    cachedProviders = res.state.providers;
    cachedDefaultProvider = res.state.default_provider;
    const saved = res.provider;
    populateApiForm(saved ?? undefined);
    setApiFeedback(`Saved provider '${saved?.id ?? apiIdInput.value.trim()}'.`);
    if (apiApplyNowCheck.checked && saved && saved.configured && lockedByOther === null) {
      await switchModel(activeSessionId, clientId, saved.id, saved.default_model || undefined);
      setApiFeedback(`Saved '${saved.id}' and switched active session to ${saved.id}:${saved.default_model || "default"}.`);
    }
  } catch (err) {
    setApiFeedback(err instanceof Error ? err.message : String(err), true);
  } finally {
    apiSaveBtn.disabled = false;
  }
}
async function executeSlashCommand(raw) {
  const parsed = parseSlashCommand(raw);
  if (!parsed) {
    return false;
  }
  if (parsed.def?.needsLock && lockedByOther !== null) {
    appendNoticeCard("SESSION LOCKED", `/${parsed.name} requires session control (currently held by ${lockedByOther}).
Try /new or /session <id>.`, true);
    return true;
  }
  switch (parsed.name) {
    case "api": {
      void openApiModal(currentProvider);
      return true;
    }
    case "help": {
      const lines = SLASH_COMMANDS.map((c) => `${c.usage.padEnd(46)} ${c.description}`).join(`
`);
      appendNoticeCard("SLASH COMMANDS", lines);
      return true;
    }
    case "tools": {
      const lines = currentTools.length === 0 ? "(no tools registered)" : currentTools.map((t) => `- ${t.name} [${t.risk}]: ${t.description}`).join(`
`);
      appendNoticeCard(`TOOLS (${currentTools.length})`, lines);
      return true;
    }
    case "skills": {
      const data = await fetchSkills(activeSessionId);
      currentActiveSkills = data.active_skills;
      updateSubbarMeta();
      const lines = data.skills.length === 0 ? `(no SKILL.md files found)
Add skills under <workspace>/.athena/skills/<name>/SKILL.md or ~/.athena/skills/<name>/SKILL.md` : data.skills.map((sk) => {
        const pinned = data.active_skills.some((a) => a.toLowerCase() === sk.name.toLowerCase());
        const extras = sk.sibling_files.length > 0 ? ` (+${sk.sibling_files.length} files)` : "";
        return `- ${sk.name} [${sk.scope}${pinned ? ", pinned" : ""}]: ${sk.description}${extras}`;
      }).join(`
`);
      appendNoticeCard(`SKILLS (${data.skills.length})`, `${lines}

Pin: /skill <name> | Unpin: /skill off <name>`);
      return true;
    }
    case "skill": {
      if (!parsed.args) {
        const pinned = currentActiveSkills.length === 0 ? "(none)" : currentActiveSkills.join(", ");
        appendNoticeCard("PINNED SKILLS", `Active: ${pinned}
Usage: /skill <name> | /skill off <name> | /skill clear`);
        return true;
      }
      const lower = parsed.args.toLowerCase();
      if (lower === "clear" || lower === "off *") {
        await dropSkill(activeSessionId, clientId, "*");
        return true;
      }
      if (lower.startsWith("off ")) {
        const target = parsed.args.slice(4).trim();
        await dropSkill(activeSessionId, clientId, target);
        return true;
      }
      await useSkill(activeSessionId, clientId, parsed.args);
      return true;
    }
    case "threads": {
      const list = await fetchThreads();
      const lines = list.length === 0 ? "(no active threads — dormant sessions wake automatically on attach)" : list.map((t) => {
        const stepInfo = t.step !== undefined ? ` step=${t.step}` : "";
        const errInfo = t.error ? ` err=${t.error}` : "";
        return `- ${t.id} (${t.name}) [${t.kind} | ${t.state}${stepInfo}] turns=${t.completed_turns} pending=${t.pending_ops} restarts=${t.restart_count}${errInfo}`;
      }).join(`
`);
      appendNoticeCard(`THREADS (${list.length})`, lines);
      return true;
    }
    case "stop": {
      await interruptSession(activeSessionId, clientId);
      appendNoticeCard("INTERRUPT SENT", `Signalled interruption for session [${activeSessionId}].`);
      return true;
    }
    case "restart": {
      const info = await restartSession(activeSessionId, clientId);
      await switchToSession(info.id);
      appendNoticeCard("SESSION RESTARTED", `Worker restarted for ${info.id} (${info.provider}:${info.model}).`);
      return true;
    }
    case "clear": {
      clearTimeline();
      return true;
    }
    case "reset": {
      await resetSession(activeSessionId, clientId);
      return true;
    }
    case "history": {
      await requestHistory(activeSessionId, clientId);
      return true;
    }
    case "compact": {
      const { keepRecentTurns, focus } = parseCompactArgs(parsed.args);
      await compactSession(activeSessionId, clientId, keepRecentTurns, focus);
      return true;
    }
    case "new": {
      const title = parsed.args || undefined;
      const created = await createSession(activeWorkspaceId, title);
      await switchToSession(created.id);
      return true;
    }
    case "session": {
      if (!parsed.args) {
        const list = sessions.map((s) => `- ${s.id} (${s.title})${s.locked_by ? ` [locked by ${s.locked_by}]` : ""}`).join(`
`);
        appendNoticeCard("SESSIONS (usage: /session <id>)", list || "(none)");
        return true;
      }
      const target = sessions.find((s) => s.id === parsed.args);
      if (!target) {
        appendNoticeCard("SESSION NOT FOUND", `Unknown session: ${parsed.args}`, true);
        return true;
      }
      await switchToSession(target.id);
      return true;
    }
    case "takeover": {
      await handleTakeover();
      return true;
    }
    case "delete": {
      const targetId = parsed.args || activeSessionId;
      await handleDeleteSession(targetId);
      return true;
    }
    case "open": {
      if (!parsed.args) {
        appendNoticeCard("OPEN WORKSPACE", "Usage: /open /path/to/folder", true);
        return true;
      }
      try {
        const res = await openWorkspace(parsed.args, clientId);
        activeWorkspaceId = res.workspace.id;
        await switchToSession(res.session.id);
      } catch (err) {
        appendNoticeCard("OPEN FAILED", err instanceof Error ? err.message : String(err), true);
      }
      return true;
    }
    case "model": {
      if (!parsed.args) {
        const list = await fetchProviders();
        const lines = list.map((p) => {
          const flag = p.configured ? "ready" : "missing key";
          const models = p.models.length > 0 ? p.models.join(", ") : p.default_model;
          return `- ${p.id} (${p.name}) [${flag}]: ${models}`;
        }).join(`
`);
        appendNoticeCard(`MODEL (${currentProvider}:${currentModel})`, `${lines}

Switch: /model <provider> [model_name]
Configure APIs & keys: /api`);
        return true;
      }
      const parts = parsed.args.split(/\s+/);
      const provider = parts[0];
      const model = parts[1];
      if (!provider) {
        return true;
      }
      await switchModel(activeSessionId, clientId, provider, model);
      return true;
    }
    case "perm": {
      if (!parsed.args) {
        appendNoticeCard("PERMISSION MODE", `Current: ${currentPermissionMode}
Usage: /perm never | necessary | always`);
        return true;
      }
      const mode = parsePermissionArg(parsed.args);
      if (!mode) {
        appendNoticeCard("INVALID PERMISSION MODE", `Unknown mode '${parsed.args}'. Use: never, necessary, always`, true);
        return true;
      }
      await setPermissionMode(activeSessionId, clientId, mode);
      appendNoticeCard("PERMISSION UPDATED", `Permission mode set to: ${mode}`);
      return true;
    }
    case "plan": {
      const raw = parsed.args.trim().toLowerCase();
      if (raw !== "on" && raw !== "off" && raw !== "true" && raw !== "false") {
        appendNoticeCard("PLAN MODE", "Usage: /plan <on|off>");
        return true;
      }
      await sendPlanToggle(raw === "on" || raw === "true");
      return true;
    }
    case "todo": {
      const arg = parsed.args.trim();
      if (!arg || arg === "show") {
        todoDockOpen = arg === "show" ? true : !todoDockOpen;
        renderTodoUi();
        if (todoDockOpen) {
          todoAddInput.focus();
        }
        return true;
      }
      if (arg === "hide") {
        todoDockOpen = false;
        renderTodoUi();
        return true;
      }
      await runTodoCommand(activeSessionId, clientId, arg);
      if (arg !== "clear" && arg !== "reset") {
        todoDockOpen = true;
        renderTodoUi();
      }
      return true;
    }
    case "sandbox": {
      if (!parsed.args) {
        appendNoticeCard("SANDBOX POLICY", `Current: mode=${currentSandboxMode}, network=${currentNetworkAccess}
Usage: /sandbox [ro|ws|off] [net:denied|localhost|allowed]`);
        return true;
      }
      const next = parseSandboxArgs(parsed.args);
      if (!next) {
        appendNoticeCard("INVALID SANDBOX ARGUMENTS", `Could not parse '${parsed.args}'.
Usage: /sandbox [ro|ws|off] [net:denied|localhost|allowed]`, true);
        return true;
      }
      await setSandboxPolicy(activeSessionId, clientId, next.mode, next.network);
      return true;
    }
    case "theme": {
      if (!parsed.args) {
        const cur = document.documentElement.dataset.theme ?? "white-purple";
        appendNoticeCard("THEME", `Current: ${cur}
Options: white-purple | ivory-gold | nocturne | olive-bronze`);
        return true;
      }
      const theme = parseThemeArg(parsed.args);
      if (!theme) {
        appendNoticeCard("UNKNOWN THEME", `Unknown theme '${parsed.args}'. Use: white-purple, ivory-gold, nocturne, olive-bronze`, true);
        return true;
      }
      applyTheme(theme);
      appendNoticeCard("THEME SWITCHED", `Active theme: ${theme}`);
      return true;
    }
    default: {
      appendNoticeCard("UNKNOWN COMMAND", `Unknown command '/${parsed.name}'. Type /help to see all commands.`, true);
      return true;
    }
  }
}
function handleEvent(event) {
  switch (event.type) {
    case "session_ready": {
      lockedByOther = null;
      currentPermissionMode = event.permission_mode;
      currentPlanMode = false;
      currentProvider = event.provider;
      currentModel = event.model;
      currentTools = event.tools;
      updatePlanUi();
      updateLockUi();
      setConnected(true);
      if (activeTurnOps.size === 0) {
        requestHistory(event.session_id, clientId);
      }
      break;
    }
    case "permission_mode_changed": {
      currentPermissionMode = event.mode;
      updateSubbarMeta();
      break;
    }
    case "plan_mode_changed": {
      currentPlanMode = event.enabled;
      updatePlanUi();
      appendNoticeCard(event.enabled ? "PLAN MODE ON" : "PLAN MODE OFF", event.enabled ? "Read-only planning active: all mutating/sensitive tools are blocked until /plan off." : "Normal execution resumed.");
      break;
    }
    case "model_changed": {
      currentProvider = event.provider;
      currentModel = event.model;
      updateSubbarMeta();
      appendNoticeCard("MODEL SWITCHED", `Active model: ${currentProvider}:${currentModel}`);
      break;
    }
    case "sandbox_changed": {
      currentSandboxMode = event.mode;
      currentNetworkAccess = event.network;
      updateSubbarMeta();
      appendNoticeCard("SANDBOX UPDATED", `Mode: ${event.mode} | Network: ${event.network}`);
      break;
    }
    case "skill_activated": {
      currentActiveSkills = event.active_skills;
      updateSubbarMeta();
      appendNoticeCard("SKILL PINNED", `Pinned ${event.skill.name} [${event.skill.scope}]: ${event.skill.description}`);
      break;
    }
    case "skill_deactivated": {
      currentActiveSkills = event.active_skills;
      updateSubbarMeta();
      appendNoticeCard("SKILL UNPINNED", `Unpinned skill: ${event.name}`);
      break;
    }
    case "session_locked": {
      lockedByOther = event.locked_by;
      clearTimeline();
      updateLockUi();
      break;
    }
    case "state_snapshot": {
      workspaces = event.workspaces;
      sessions = event.sessions;
      const current = sessions.find((s) => s.id === activeSessionId);
      if (current && current.locked_by && current.locked_by !== clientId) {
        lockedByOther = current.locked_by;
      } else if (current && (current.locked_by === clientId || current.locked_by === null)) {
        lockedByOther = null;
      }
      updateLockUi();
      renderSidebar();
      break;
    }
    case "history_snapshot": {
      if (activeTurnOps.size === 0) {
        renderHistorySnapshot(event.messages, event.entries);
      }
      break;
    }
    case "session_deleted": {
      if (event.session_id === activeSessionId) {
        if (activeSource) {
          activeSource.close();
          activeSource = null;
        }
        lockedByOther = null;
        clearTimeline();
        const fallback = sessions.find((s) => s.id !== event.session_id && s.workspace_id === activeWorkspaceId) ?? sessions.find((s) => s.id !== event.session_id);
        if (fallback) {
          switchToSession(fallback.id);
        } else {
          appendNoticeCard("SESSION DELETED", `Session [${event.session_id}] was deleted. Use /new to create a session.`);
        }
      }
      break;
    }
    case "turn_started": {
      activeTurnOps.add(event.op_id);
      updateSubmitState();
      ensureTurnCard(event.op_id);
      break;
    }
    case "step_started": {
      const card = ensureTurnCard(event.op_id);
      card.streamedText = "";
      card.statusEl.textContent = `STEP ${event.step}`;
      break;
    }
    case "model_delta": {
      const card = ensureTurnCard(event.op_id);
      if (event.kind === "reasoning") {
        const box = ensureReasoningBox(card, event.step, true, `STEP ${event.step} · THINKING...`);
        const next = (card.streamedReasoning.get(event.step) ?? "") + event.delta;
        card.streamedReasoning.set(event.step, next);
        box.body.textContent = next;
        card.statusEl.textContent = `STEP ${event.step} · THINKING...`;
      } else {
        card.streamedText += event.delta;
        scheduleStreamRender(card);
        card.statusEl.textContent = `STEP ${event.step} · STREAMING`;
      }
      scrollToBottom();
      break;
    }
    case "model_output": {
      const card = ensureTurnCard(event.op_id);
      if (event.reasoning && event.reasoning.trim().length > 0 && !card.reasoningBoxes.has(event.step)) {
        const box = ensureReasoningBox(card, event.step, false, `STEP ${event.step} · THOUGHT PROCESS`);
        box.body.textContent = event.reasoning;
      }
      const existingBox = card.reasoningBoxes.get(event.step);
      if (existingBox) {
        existingBox.summaryLabel.textContent = `STEP ${event.step} · THOUGHT PROCESS`;
        if (event.tool_call_count > 0) {
          existingBox.details.open = false;
        }
      }
      if (event.tool_call_count > 0) {
        if (card.renderRaf !== null) {
          window.cancelAnimationFrame(card.renderRaf);
          card.renderRaf = null;
        }
        card.streamedText = "";
        card.replyEl.replaceChildren();
      }
      break;
    }
    case "approval_required": {
      const card = ensureTurnCard(event.op_id);
      card.statusEl.textContent = `STEP ${event.step} · AWAITING APPROVAL`;
      appendApprovalCard(card, event.approval_id, event.step, event.call.name, event.call.args, event.reason);
      break;
    }
    case "approval_resolved": {
      const box = approvals.get(event.approval_id);
      if (box) {
        box.allowBtn.disabled = true;
        box.allowSessionBtn.disabled = true;
        box.denyBtn.disabled = true;
        box.badgeEl.className = `approval-badge approval-${event.decision === "deny" ? "deny" : "allow"}`;
        box.badgeEl.textContent = event.decision === "allow" ? "ALLOWED" : event.decision === "allow_session" ? "ALLOWED (SESSION)" : "DENIED";
      }
      break;
    }
    case "tool_started": {
      const card = ensureTurnCard(event.op_id);
      appendStepLine(card, iconForTool(event.call.name), `STEP ${event.step} -> ${event.call.name}`, event.call.args || "(no args)", "info");
      break;
    }
    case "subagent_progress": {
      const card = ensureTurnCard(event.op_id);
      const tone = event.phase === "error" || event.phase === "tool_error" ? "err" : event.phase === "completed" || event.phase === "tool_done" ? "ok" : "info";
      appendStepLine(card, tone === "err" ? "cross" : tone === "ok" ? "check" : "search", `SUBAGENT ${event.subagent_id} (${event.profile}) · STEP ${event.step} · ${event.phase}`, event.detail, tone);
      break;
    }
    case "hook_executed": {
      const card = ensureTurnCard(event.op_id);
      const tone = event.blocked || !event.ok ? "err" : "ok";
      const label = event.blocked ? `STEP ${event.step} · HOOK ${event.event} BLOCKED` : event.ok ? `STEP ${event.step} · HOOK ${event.event}` : `STEP ${event.step} · HOOK ${event.event} ERR`;
      const detail = event.output ? `${event.command}\n${event.output}` : event.command;
      appendStepLine(card, event.blocked ? "shield" : tone === "err" ? "cross" : "check", label, detail, tone);
      break;
    }
    case "tool_finished": {
      const card = ensureTurnCard(event.op_id);
      appendStepLine(card, event.result.is_error ? "cross" : "check", `STEP ${event.step} <- ${event.result.is_error ? "ERR" : "OK"}`, event.result.output, event.result.is_error ? "err" : "ok");
      break;
    }
    case "tool_output_delta": {
      const card = ensureTurnCard(event.op_id);
      appendCommandOutputDelta(card, event.step, event.call_id, event.stream, event.chunk);
      break;
    }
    case "compaction_started": {
      const mode = event.manual ? "MANUAL" : "AUTO";
      appendNoticeCard("COMPACTING CONTEXT", `Summarizing older turns (${mode})...`);
      break;
    }
    case "compaction_completed": {
      if (event.skipped_reason) {
        appendNoticeCard("COMPACTION SKIPPED", event.skipped_reason);
      } else {
        const mode = event.used_fallback ? "fallback" : "llm";
        appendNoticeCard("CONTEXT COMPACTED", `${event.compacted_turns} turn(s) compressed (${event.kept_turns} kept) · ~${event.tokens_before} -> ~${event.tokens_after} tokens [${mode}]`);
      }
      break;
    }
    case "turn_completed": {
      activeTurnOps.delete(event.op_id);
      updateSubmitState();
      const card = ensureTurnCard(event.op_id);
      card.root.classList.remove("is-running");
      if (card.renderRaf !== null) {
        window.cancelAnimationFrame(card.renderRaf);
        card.renderRaf = null;
      }
      if (card.activityCount > 0) {
        touchActivity(card, undefined, false);
      }
      card.statusEl.textContent = `${event.steps} STEP${event.steps === 1 ? "" : "S"} · ${event.stop_reason.toUpperCase()}`;
      renderMarkdown(card.replyEl, event.reply || `(stopped: ${event.stop_reason})`);
      scrollToBottom();
      break;
    }
    case "session_reset": {
      currentPlanItems = [];
      currentPlanExplanation = null;
      todoDockOpen = false;
      renderTodoUi();
      clearTimeline();
      break;
    }
    case "plan_updated": {
      currentPlanItems = event.items ?? [];
      currentPlanExplanation = event.explanation ?? null;
      if (currentPlanItems.length > 0 && event.from_tool) {
        todoDockOpen = true;
      } else if (currentPlanItems.length === 0) {
        todoDockOpen = false;
      }
      renderTodoUi();
      if (event.from_tool && event.op_id) {
        const card = turns.get(event.op_id);
        if (card) {
          const done = currentPlanItems.filter((i) => i.status === "completed").length;
          appendStepLine(
            card,
            "check",
            `STEP ${event.step ?? "?"} -> PLAN (${done}/${currentPlanItems.length} done)`,
            currentPlanItems.map((it) => `[${statusPillLabel(it.status)}] ${it.content}`).join("\n") || "(empty plan)",
            "ok"
          );
        }
      }
      break;
    }
    case "error": {
      if (event.op_id && activeTurnOps.has(event.op_id)) {
        activeTurnOps.delete(event.op_id);
        updateSubmitState();
      }
      if (event.op_id) {
        const card = ensureTurnCard(event.op_id);
        card.root.classList.remove("is-running");
        if (card.renderRaf !== null) {
          window.cancelAnimationFrame(card.renderRaf);
          card.renderRaf = null;
        }
        card.statusEl.textContent = `ERROR: ${event.code.toUpperCase()}`;
        card.replyEl.classList.add("reply-error");
        card.replyEl.textContent = event.message;
      } else {
        sessionMeta.textContent = `error [${event.code}]: ${event.message}`;
      }
      break;
    }
    default:
      break;
  }
}
async function handleTakeover() {
  lockTakeoverBtn.disabled = true;
  try {
    await takeoverSession(activeSessionId, clientId);
    if (!activeSource) {
      await switchToSession(activeSessionId);
    }
  } catch (err) {
    appendNoticeCard("TAKEOVER FAILED", err instanceof Error ? err.message : String(err), true);
  } finally {
    lockTakeoverBtn.disabled = false;
  }
}
async function handleDeleteSession(sessionId) {
  if (!sessionId) {
    return;
  }
  const deletingActive = sessionId === activeSessionId;
  if (deletingActive && activeSource) {
    activeSource.close();
    activeSource = null;
  }
  try {
    await deleteSession(sessionId, clientId);
    const remaining = sessions.filter((s) => s.id !== sessionId);
    sessions = remaining;
    if (deletingActive) {
      lockedByOther = null;
      const nextSameWs = remaining.find((s) => s.workspace_id === activeWorkspaceId);
      const nextAny = nextSameWs ?? remaining[0];
      if (nextAny) {
        await switchToSession(nextAny.id);
      } else {
        const fresh = await createSession(activeWorkspaceId, "Main Session");
        await switchToSession(fresh.id);
      }
    } else {
      renderSidebar();
    }
  } catch (err) {
    if (deletingActive && !activeSource) {
      await switchToSession(sessionId);
    }
    appendNoticeCard("DELETE FAILED", err instanceof Error ? err.message : String(err), true);
  }
}
function attachEventSource(sessionId) {
  if (activeSource) {
    activeSource.close();
    activeSource = null;
  }
  const source = subscribeSessionEvents(sessionId, clientId, (ev) => {
    if (source !== activeSource) {
      return;
    }
    handleEvent(ev);
  }, (connected) => {
    if (source !== activeSource) {
      return;
    }
    setConnected(connected);
  });
  activeSource = source;
}
async function switchToSession(nextSessionId) {
  const gen = ++switchGen;
  const prevSessionId = activeSessionId;
  if (activeSource) {
    activeSource.close();
    activeSource = null;
  }
  if (prevSessionId && lockedByOther === null) {
    try {
      await releaseSession(prevSessionId, clientId);
    } catch {}
  }
  if (gen !== switchGen) {
    return;
  }
  activeSessionId = nextSessionId;
  window.sessionStorage.setItem(SESSION_STORAGE_KEY, activeSessionId);
  lockedByOther = null;
  currentPlanMode = false;
  currentPlanItems = [];
  currentPlanExplanation = null;
  todoDockOpen = false;
  renderTodoUi();
  clearTimeline();
  updatePlanUi();
  renderSidebar();
  attachEventSource(activeSessionId);
}
async function submitPromptText(raw) {
  const text = raw.trim();
  if (!text) {
    return;
  }
  hideSlashMenu();
  if (text.startsWith("/")) {
    inputEl.value = "";
    autoResizeComposer();
    try {
      await executeSlashCommand(text);
    } catch (err) {
      if (err instanceof SessionLockedError) {
        lockedByOther = err.lockedBy;
        updateLockUi();
        return;
      }
      appendNoticeCard("COMMAND ERROR", err instanceof Error ? err.message : String(err), true);
    }
    return;
  }
  if (submittingPrompt || activeTurnOps.size > 0) {
    return;
  }
  if (lockedByOther !== null) {
    appendNoticeCard("SESSION LOCKED", `Cannot send prompt while ${lockedByOther} holds [${activeSessionId}].
Use /new or /session <id>.`, true);
    return;
  }
  inputEl.value = "";
  autoResizeComposer();
  submittingPrompt = true;
  updateSubmitState();
  try {
    const res = await sendPrompt(activeSessionId, clientId, text);
    pendingPrompts.set(res.op_id, text);
    const existing = turns.get(res.op_id);
    if (existing) {
      const userText = existing.root.querySelector(".user-text");
      if (userText) {
        userText.textContent = text;
      }
    }
  } catch (err) {
    if (err instanceof SessionLockedError) {
      lockedByOther = err.lockedBy;
      updateLockUi();
      return;
    }
    const message = err instanceof Error ? err.message : String(err);
    sessionMeta.textContent = `request failed: ${message}`;
  } finally {
    submittingPrompt = false;
    updateSubmitState();
  }
}
async function handleCreateNewSession() {
  try {
    const created = await createSession(activeWorkspaceId);
    await switchToSession(created.id);
  } catch (err) {
    appendNoticeCard("CREATE SESSION FAILED", err instanceof Error ? err.message : String(err), true);
  }
}
form.addEventListener("submit", (e) => {
  e.preventDefault();
  submitPromptText(inputEl.value);
});
inputEl.addEventListener("input", () => {
  autoResizeComposer();
  renderSlashMenu();
});
inputEl.addEventListener("keydown", (e) => {
  if (e.isComposing || e.keyCode === 229) {
    return;
  }
  if (!slashMenu.hidden && slashMatches.length > 0) {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      slashSelectedIdx = (slashSelectedIdx + 1) % slashMatches.length;
      renderSlashMenu();
      return;
    }
    if (e.key === "ArrowUp") {
      e.preventDefault();
      slashSelectedIdx = (slashSelectedIdx - 1 + slashMatches.length) % slashMatches.length;
      renderSlashMenu();
      return;
    }
    if (e.key === "Tab") {
      e.preventDefault();
      const selected = slashMatches[slashSelectedIdx];
      if (selected) {
        applySlashCompletion(selected);
      }
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      hideSlashMenu();
      return;
    }
    if (e.key === "Enter" && !e.shiftKey) {
      const parsed = parseSlashCommand(inputEl.value);
      const selected = slashMatches[slashSelectedIdx];
      if (selected && (!parsed?.def || parsed.name !== selected.name)) {
        e.preventDefault();
        if (selected.takesArgs) {
          applySlashCompletion(selected);
        } else {
          inputEl.value = `/${selected.name}`;
          submitPromptText(inputEl.value);
        }
        return;
      }
    }
  }
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    submitPromptText(inputEl.value);
  }
});
newSessionBtn.addEventListener("click", () => {
  handleCreateNewSession();
});
lockNewSessionBtn.addEventListener("click", () => {
  handleCreateNewSession();
});
lockTakeoverBtn.addEventListener("click", () => {
  handleTakeover();
});
todoBtn.addEventListener("click", () => {
  todoDockOpen = !todoDockOpen;
  renderTodoUi();
  if (todoDockOpen && currentPlanItems.length === 0) {
    todoAddInput.focus();
  }
});
todoHideBtn.addEventListener("click", () => {
  todoDockOpen = false;
  renderTodoUi();
});
todoClearBtn.addEventListener("click", () => {
  if (lockedByOther !== null) {
    appendNoticeCard("SESSION LOCKED", `Cannot clear tasks while ${lockedByOther} owns [${activeSessionId}].`, true);
    return;
  }
  runTodoCommand(activeSessionId, clientId, "clear").catch((err) => {
    appendNoticeCard("TODO ERROR", err instanceof Error ? err.message : String(err), true);
  });
});
todoAddForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const text = todoAddInput.value.trim();
  if (!text) {
    return;
  }
  if (lockedByOther !== null) {
    appendNoticeCard("SESSION LOCKED", `Cannot add tasks while ${lockedByOther} owns [${activeSessionId}].`, true);
    return;
  }
  todoAddInput.value = "";
  runTodoCommand(activeSessionId, clientId, `add ${text}`).catch((err) => {
    todoAddInput.value = text;
    appendNoticeCard("TODO ERROR", err instanceof Error ? err.message : String(err), true);
  });
});
planBtn.addEventListener("click", () => {
  if (lockedByOther !== null) {
    appendNoticeCard("SESSION LOCKED", `Cannot toggle Plan Mode while ${lockedByOther} owns [${activeSessionId}].`, true);
    return;
  }
  sendPlanToggle(!currentPlanMode);
});
themeBtn.addEventListener("click", () => {
  const cur = document.documentElement.dataset.theme ?? "white-purple";
  const curIdx = THEME_ORDER.indexOf(cur);
  const next = THEME_ORDER[(curIdx + 1) % THEME_ORDER.length] ?? "white-purple";
  applyTheme(next);
});
stopBtn.addEventListener("click", () => {
  interruptSession(activeSessionId, clientId).catch((err) => {
    appendNoticeCard("INTERRUPT FAILED", err instanceof Error ? err.message : String(err), true);
  });
});
apiCloseBtn.addEventListener("click", () => {
  closeApiModal();
});
apiModal.addEventListener("click", (e) => {
  if (e.target === apiModal) {
    closeApiModal();
  }
});
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !apiModal.hidden) {
    e.preventDefault();
    closeApiModal();
  }
});
apiNewBtn.addEventListener("click", () => {
  setApiFeedback(null);
  populateApiForm(undefined);
  apiIdInput.focus();
});
apiKeyToggleBtn.addEventListener("click", () => {
  const show = apiKeyInput.type === "password";
  apiKeyInput.type = show ? "text" : "password";
  apiKeyToggleBtn.textContent = show ? "HIDE" : "SHOW";
});
apiTestBtn.addEventListener("click", () => {
  handleTestProvider();
});
apiForm.addEventListener("submit", (e) => {
  e.preventDefault();
  handleSaveProvider();
});
workspaceForm.addEventListener("submit", async (e) => {
  e.preventDefault();
  workspaceErrorEl.hidden = true;
  const folder = workspaceInput.value.trim();
  if (!folder) {
    return;
  }
  try {
    const res = await openWorkspace(folder, clientId);
    workspaceInput.value = "";
    activeWorkspaceId = res.workspace.id;
    await switchToSession(res.session.id);
  } catch (err) {
    workspaceErrorEl.textContent = err instanceof Error ? err.message : String(err);
    workspaceErrorEl.hidden = false;
  }
});
window.addEventListener("pagehide", () => {
  if (lockedByOther === null && activeSessionId) {
    fetch("/sessions/release", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ session_id: activeSessionId, client_id: clientId }),
      keepalive: true
    });
  }
});
async function bootstrap() {
  try {
    const snap = await fetchState();
    workspaces = snap.workspaces;
    sessions = snap.sessions;
    if (!sessions.some((s) => s.id === activeSessionId) && sessions[0]) {
      activeSessionId = sessions[0].id;
      window.sessionStorage.setItem(SESSION_STORAGE_KEY, activeSessionId);
    }
    renderSidebar();
  } catch {}
  attachEventSource(activeSessionId);
}
applyTheme(window.localStorage.getItem(THEME_STORAGE_KEY) ?? "white-purple");
hydrateStaticIcons();
bootstrap();
