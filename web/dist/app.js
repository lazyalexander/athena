// ../../Desktop/athena/web/src/protocol.ts
var EVENT_TYPES = [
  "session_ready",
  "permission_mode_changed",
  "session_locked",
  "state_snapshot",
  "turn_started",
  "step_started",
  "model_output",
  "approval_required",
  "approval_resolved",
  "tool_started",
  "tool_finished",
  "turn_completed",
  "history_snapshot",
  "tools_list",
  "session_reset",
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
  try {
    const parsed = JSON.parse(text);
    if (res.status === 423 || parsed.error === "session_locked") {
      throw new SessionLockedError(parsed.session_id ?? "unknown", parsed.locked_by ?? "another client");
    }
    throw new Error(parsed.error ?? `HTTP ${res.status}`);
  } catch (err) {
    if (err instanceof SessionLockedError) {
      throw err;
    }
    throw new Error(text || `HTTP ${res.status}`);
  }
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

// ../../Desktop/athena/web/src/app.ts
var CLIENT_STORAGE_KEY = "athena_tab_client_id";
var SESSION_STORAGE_KEY = "athena_tab_session_id";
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
var threadMeta = requireEl("thread-meta");
var toolsBar = requireEl("tools-bar");
var permButtons = Array.from(document.querySelectorAll("[data-perm]"));
var workspaceListEl = requireEl("workspace-list");
var sessionListEl = requireEl("session-list");
var workspaceForm = requireEl("workspace-form");
var workspaceInput = requireEl("workspace-input");
var workspaceErrorEl = requireEl("workspace-error");
var newSessionBtn = requireEl("new-session-btn");
var lockBanner = requireEl("lock-banner");
var lockReason = requireEl("lock-reason");
var lockNewSessionBtn = requireEl("lock-new-session-btn");
var lockRetryBtn = requireEl("lock-retry-btn");
var timeline = requireEl("timeline");
var emptyState = requireEl("empty-state");
var form = requireEl("prompt-form");
var inputEl = requireEl("prompt-input");
var sendBtn = requireEl("send-btn");
var resetBtn = requireEl("reset-btn");
var workspaces = [];
var sessions = [];
var activeWorkspaceId = "ws-1";
var activeSessionId = window.sessionStorage.getItem(SESSION_STORAGE_KEY) ?? "sess-1";
var activeSource = null;
var lockedByOther = null;
var currentPermissionMode = "when_necessary";
var activeTurnCount = 0;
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
function setConnected(connected) {
  if (lockedByOther) {
    statusDot.dataset.state = "locked";
    statusText.textContent = "Locked";
    return;
  }
  statusDot.dataset.state = connected ? "online" : "offline";
  statusText.textContent = connected ? "Connected" : "Reconnecting...";
}
function renderPermissionButtons() {
  const isLocked = lockedByOther !== null;
  for (const btn of permButtons) {
    const mode = btn.dataset.perm;
    btn.classList.toggle("is-active", mode === currentPermissionMode);
    btn.disabled = isLocked;
  }
}
function updateLockUi() {
  const isLocked = lockedByOther !== null;
  lockBanner.hidden = !isLocked;
  if (isLocked) {
    lockReason.textContent = `Session [${activeSessionId}] is currently owned by ${lockedByOther}. Only one active client and one worker thread may drive a session at a time.`;
    statusDot.dataset.state = "locked";
    statusText.textContent = "Locked";
  }
  inputEl.disabled = isLocked;
  resetBtn.disabled = isLocked;
  renderPermissionButtons();
  updateSubmitState();
}
function updateSubmitState() {
  sendBtn.disabled = lockedByOther !== null || activeTurnCount > 0;
}
function renderTools(tools) {
  toolsBar.replaceChildren();
  for (const tool of tools) {
    const badge = document.createElement("span");
    badge.className = `tool-badge${tool.risk === "sensitive" ? " tool-sensitive" : ""}`;
    badge.title = `${tool.description} (${tool.risk})`;
    badge.textContent = tool.risk === "sensitive" ? `${tool.name} *` : tool.name;
    toolsBar.appendChild(badge);
  }
}
function renderSidebar() {
  const activeSession = sessions.find((s) => s.id === activeSessionId);
  if (activeSession) {
    activeWorkspaceId = activeSession.workspace_id;
    currentPermissionMode = activeSession.permission_mode;
    sessionMeta.textContent = `${activeSession.title} (${activeSession.id})`;
    threadMeta.textContent = `thread: ${activeSession.thread_name}`;
    renderPermissionButtons();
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
    const title = document.createElement("span");
    title.className = "nav-title";
    title.textContent = ws.name;
    const sub = document.createElement("span");
    sub.className = "nav-sub";
    sub.textContent = ws.path;
    btn.append(title, sub);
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
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `nav-item session-item${sess.id === activeSessionId ? " is-active" : ""}`;
    const top = document.createElement("div");
    top.className = "session-row";
    const title = document.createElement("span");
    title.className = "nav-title";
    title.textContent = sess.title;
    const pill = document.createElement("span");
    if (sess.locked_by === clientId) {
      pill.className = "lock-pill lock-mine";
      pill.textContent = "Mine";
    } else if (sess.locked_by) {
      pill.className = "lock-pill lock-busy";
      pill.textContent = "Locked";
    } else {
      pill.className = "lock-pill lock-free";
      pill.textContent = "Free";
    }
    top.append(title, pill);
    const sub = document.createElement("span");
    sub.className = "nav-sub";
    sub.textContent = `${sess.id} · ${sess.permission_mode}`;
    btn.append(top, sub);
    btn.addEventListener("click", () => {
      if (sess.id !== activeSessionId) {
        switchToSession(sess.id);
      }
    });
    sessionListEl.appendChild(btn);
  }
}
function clearTimeline() {
  turns.clear();
  approvals.clear();
  pendingPrompts.clear();
  activeTurnCount = 0;
  timeline.replaceChildren(emptyState);
  emptyState.hidden = false;
  updateSubmitState();
}
function ensureTurnCard(opId, initialPrompt) {
  const existing = turns.get(opId);
  if (existing) {
    return existing;
  }
  emptyState.hidden = true;
  const root = document.createElement("article");
  root.className = "turn-card";
  root.dataset.opId = opId;
  const userRow = document.createElement("div");
  userRow.className = "turn-user";
  const userTag = document.createElement("span");
  userTag.className = "role-tag";
  userTag.textContent = "YOU";
  const userPrompt = document.createElement("p");
  userPrompt.className = "user-text";
  userPrompt.textContent = initialPrompt ?? pendingPrompts.get(opId) ?? "(prompt)";
  userRow.append(userTag, userPrompt);
  const stepsEl = document.createElement("div");
  stepsEl.className = "turn-steps";
  const assistantRow = document.createElement("div");
  assistantRow.className = "turn-assistant";
  const assistantHeader = document.createElement("div");
  assistantHeader.className = "assistant-header";
  const assistantTag = document.createElement("span");
  assistantTag.className = "role-tag role-agent";
  assistantTag.textContent = "ATHENA";
  const statusEl = document.createElement("span");
  statusEl.className = "turn-status";
  statusEl.textContent = "running";
  assistantHeader.append(assistantTag, statusEl);
  const replyEl = document.createElement("div");
  replyEl.className = "assistant-reply";
  assistantRow.append(assistantHeader, replyEl);
  root.append(userRow, stepsEl, assistantRow);
  timeline.appendChild(root);
  const card = { opId, root, stepsEl, replyEl, statusEl };
  turns.set(opId, card);
  scrollToBottom();
  return card;
}
function appendStepLine(card, label, body, kind) {
  const line = document.createElement("div");
  line.className = `step-line step-${kind}`;
  const badge = document.createElement("span");
  badge.className = "step-label";
  badge.textContent = label;
  const code = document.createElement("code");
  code.textContent = body;
  line.append(badge, code);
  card.stepsEl.appendChild(line);
  scrollToBottom();
}
function appendApprovalCard(card, approvalId, step, toolName, args, reason) {
  const box = document.createElement("div");
  box.className = "approval-box";
  const header = document.createElement("div");
  header.className = "approval-head";
  const title = document.createElement("strong");
  title.textContent = `Approval required (step ${step}): ${toolName}`;
  const badgeEl = document.createElement("span");
  badgeEl.className = "approval-badge approval-pending";
  badgeEl.textContent = "pending";
  header.append(title, badgeEl);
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
  allowBtn.textContent = "Allow";
  const denyBtn = document.createElement("button");
  denyBtn.type = "button";
  denyBtn.className = "btn-deny";
  denyBtn.textContent = "Deny";
  const sendDecision = async (decision) => {
    allowBtn.disabled = true;
    denyBtn.disabled = true;
    badgeEl.textContent = "submitting...";
    try {
      await resolveApproval(activeSessionId, clientId, approvalId, decision);
    } catch (err) {
      badgeEl.textContent = err instanceof Error ? err.message : "failed";
      allowBtn.disabled = false;
      denyBtn.disabled = false;
    }
  };
  allowBtn.addEventListener("click", () => void sendDecision("allow"));
  denyBtn.addEventListener("click", () => void sendDecision("deny"));
  actions.append(allowBtn, denyBtn);
  box.append(header, reasonEl, argsEl, actions);
  card.stepsEl.appendChild(box);
  approvals.set(approvalId, { root: box, badgeEl, allowBtn, denyBtn });
  scrollToBottom();
}
function renderHistorySnapshot(messages) {
  const nonSystem = messages.filter((m) => m.role !== "system");
  if (nonSystem.length === 0) {
    clearTimeline();
    return;
  }
  clearTimeline();
  let currentCard = null;
  let histIdx = 0;
  for (const msg of nonSystem) {
    if (msg.role === "user") {
      histIdx += 1;
      currentCard = ensureTurnCard(`hist_${histIdx}`, msg.content);
      currentCard.statusEl.textContent = "restored";
    } else if (msg.role === "assistant" && currentCard) {
      for (const call of msg.tool_calls) {
        appendStepLine(currentCard, `tool -> ${call.name}`, call.args || "(no args)", "info");
      }
      if (msg.tool_calls.length === 0) {
        currentCard.replyEl.textContent = msg.content;
      }
    } else if (msg.role === "tool" && currentCard) {
      appendStepLine(currentCard, `tool <- ${msg.tool_name ?? "result"}`, msg.content, "ok");
    }
  }
}
function scrollToBottom() {
  timeline.scrollTop = timeline.scrollHeight;
}
function handleEvent(event) {
  switch (event.type) {
    case "session_ready": {
      lockedByOther = null;
      currentPermissionMode = event.permission_mode;
      updateLockUi();
      setConnected(true);
      renderTools(event.tools);
      requestHistory(event.session_id, clientId);
      break;
    }
    case "permission_mode_changed": {
      currentPermissionMode = event.mode;
      renderPermissionButtons();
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
      } else if (current && current.locked_by === clientId) {
        lockedByOther = null;
      }
      updateLockUi();
      renderSidebar();
      break;
    }
    case "history_snapshot": {
      renderHistorySnapshot(event.messages);
      break;
    }
    case "turn_started": {
      activeTurnCount += 1;
      updateSubmitState();
      ensureTurnCard(event.op_id);
      break;
    }
    case "step_started": {
      const card = ensureTurnCard(event.op_id);
      card.statusEl.textContent = `step ${event.step}`;
      break;
    }
    case "approval_required": {
      const card = ensureTurnCard(event.op_id);
      card.statusEl.textContent = `step ${event.step} · waiting for approval`;
      appendApprovalCard(card, event.approval_id, event.step, event.call.name, event.call.args, event.reason);
      break;
    }
    case "approval_resolved": {
      const box = approvals.get(event.approval_id);
      if (box) {
        box.allowBtn.disabled = true;
        box.denyBtn.disabled = true;
        box.badgeEl.className = `approval-badge approval-${event.decision}`;
        box.badgeEl.textContent = event.decision === "allow" ? "allowed" : "denied";
      }
      break;
    }
    case "tool_started": {
      const card = ensureTurnCard(event.op_id);
      appendStepLine(card, `step ${event.step} -> ${event.call.name}`, event.call.args || "(no args)", "info");
      break;
    }
    case "tool_finished": {
      const card = ensureTurnCard(event.op_id);
      appendStepLine(card, `step ${event.step} <- ${event.result.is_error ? "err" : "ok"}`, event.result.output, event.result.is_error ? "err" : "ok");
      break;
    }
    case "turn_completed": {
      activeTurnCount = Math.max(0, activeTurnCount - 1);
      updateSubmitState();
      const card = ensureTurnCard(event.op_id);
      card.statusEl.textContent = `${event.steps} step${event.steps === 1 ? "" : "s"} · ${event.stop_reason}`;
      card.replyEl.textContent = event.reply || `(stopped: ${event.stop_reason})`;
      scrollToBottom();
      break;
    }
    case "session_reset": {
      clearTimeline();
      break;
    }
    case "error": {
      activeTurnCount = Math.max(0, activeTurnCount - 1);
      updateSubmitState();
      if (event.op_id) {
        const card = ensureTurnCard(event.op_id);
        card.statusEl.textContent = `error: ${event.code}`;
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
async function switchToSession(nextSessionId) {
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
  activeSessionId = nextSessionId;
  window.sessionStorage.setItem(SESSION_STORAGE_KEY, activeSessionId);
  lockedByOther = null;
  clearTimeline();
  renderSidebar();
  activeSource = subscribeSessionEvents(activeSessionId, clientId, handleEvent, setConnected);
}
async function submitPromptText(raw) {
  const text = raw.trim();
  if (!text || activeTurnCount > 0 || lockedByOther !== null) {
    return;
  }
  inputEl.value = "";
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
  }
}
async function handleCreateNewSession() {
  const created = await createSession(activeWorkspaceId);
  await switchToSession(created.id);
}
form.addEventListener("submit", (e) => {
  e.preventDefault();
  submitPromptText(inputEl.value);
});
inputEl.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) {
    e.preventDefault();
    submitPromptText(inputEl.value);
  }
});
resetBtn.addEventListener("click", () => {
  resetSession(activeSessionId, clientId).catch((err) => {
    if (err instanceof SessionLockedError) {
      lockedByOther = err.lockedBy;
      updateLockUi();
    }
  });
});
for (const btn of permButtons) {
  btn.addEventListener("click", () => {
    const mode = btn.dataset.perm;
    if (!mode || lockedByOther !== null) {
      return;
    }
    setPermissionMode(activeSessionId, clientId, mode).catch((err) => {
      if (err instanceof SessionLockedError) {
        lockedByOther = err.lockedBy;
        updateLockUi();
      }
    });
  });
}
newSessionBtn.addEventListener("click", () => {
  handleCreateNewSession();
});
lockNewSessionBtn.addEventListener("click", () => {
  handleCreateNewSession();
});
lockRetryBtn.addEventListener("click", () => {
  switchToSession(activeSessionId);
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
for (const chip of document.querySelectorAll("[data-demo]")) {
  chip.addEventListener("click", () => {
    const prompt = chip.dataset.demo;
    if (prompt) {
      submitPromptText(prompt);
    }
  });
}
window.addEventListener("pagehide", () => {
  if (lockedByOther === null && activeSessionId) {
    navigator.sendBeacon("/sessions/release", JSON.stringify({ session_id: activeSessionId, client_id: clientId }));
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
  activeSource = subscribeSessionEvents(activeSessionId, clientId, handleEvent, setConnected);
}
bootstrap();
