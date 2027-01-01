import type { NetworkAccess, PermissionMode, SandboxMode } from "./protocol.ts";

export interface SlashCommandDef {
  name: string;
  usage: string;
  description: string;
  takesArgs: boolean;
  needsLock: boolean;
}

export const SLASH_COMMANDS: ReadonlyArray<SlashCommandDef> = [
  {
    name: "help",
    usage: "/help",
    description: "List available slash commands",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "api",
    usage: "/api",
    description: "Open API & custom model endpoint configuration modal (aliases: /apikey, /providers)",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "model",
    usage: "/model [provider] [model]",
    description: "Show or switch active LLM provider/model (alias: /m)",
    takesArgs: true,
    needsLock: true,
  },
  {
    name: "perm",
    usage: "/perm [never|necessary|always]",
    description: "Show or set tool approval policy",
    takesArgs: true,
    needsLock: true,
  },
  {
    name: "plan",
    usage: "/plan <on|off>",
    description: "Toggle read-only Plan Mode (blocks all mutating/sensitive tools)",
    takesArgs: true,
    needsLock: true,
  },
  {
    name: "todo",
    usage: "/todo [add <text>|start <#>|done <#>|cancel <#>|rm <#>|clear]",
    description: "Open or manage the session task plan checklist (aliases: /todos, /tasks)",
    takesArgs: true,
    needsLock: false,
  },
  {
    name: "sandbox",
    usage: "/sandbox [ro|ws|off] [net:<denied|localhost|allowed>]",
    description: "Show or set OS sandbox (macOS Seatbelt / Linux bwrap) & network policy (alias: /sb)",
    takesArgs: true,
    needsLock: true,
  },
  {
    name: "new",
    usage: "/new [title]",
    description: "Create a new session in current workspace",
    takesArgs: true,
    needsLock: false,
  },
  {
    name: "session",
    usage: "/session <id>",
    description: "Switch to another session (alias: /s)",
    takesArgs: true,
    needsLock: false,
  },
  {
    name: "takeover",
    usage: "/takeover",
    description: "Take over control of the current locked session",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "delete",
    usage: "/delete [session_id]",
    description: "Delete a session and its stored history (aliases: /del, /rm)",
    takesArgs: true,
    needsLock: false,
  },
  {
    name: "open",
    usage: "/open <folder>",
    description: "Open a local folder as workspace (alias: /ws)",
    takesArgs: true,
    needsLock: false,
  },
  {
    name: "tools",
    usage: "/tools",
    description: "Show registered tools and risk level",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "skills",
    usage: "/skills",
    description: "List workspace & global SKILL.md capabilities",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "skill",
    usage: "/skill <name | off <name> | clear>",
    description: "Pin or unpin a SKILL.md in current session (alias: /sk)",
    takesArgs: true,
    needsLock: true,
  },
  {
    name: "threads",
    usage: "/threads",
    description: "Inspect supervised worker threads and states (alias: /ps)",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "stop",
    usage: "/stop",
    description: "Interrupt active turn or approval wait (alias: /abort)",
    takesArgs: false,
    needsLock: true,
  },
  {
    name: "restart",
    usage: "/restart",
    description: "Restart current session worker thread from disk history",
    takesArgs: false,
    needsLock: true,
  },
  {
    name: "history",
    usage: "/history",
    description: "Reload conversation history from session",
    takesArgs: false,
    needsLock: true,
  },
  {
    name: "compact",
    usage: "/compact [keep_turns] [focus]",
    description: "Summarize older turns while keeping recent N turns",
    takesArgs: true,
    needsLock: true,
  },
  {
    name: "reset",
    usage: "/reset",
    description: "Reset current session conversation",
    takesArgs: false,
    needsLock: true,
  },
  {
    name: "clear",
    usage: "/clear",
    description: "Clear timeline display locally",
    takesArgs: false,
    needsLock: false,
  },
  {
    name: "theme",
    usage: "/theme <white-purple|ivory-gold|nocturne|olive-bronze>",
    description: "Switch UI color theme",
    takesArgs: true,
    needsLock: false,
  },
];

export interface ParsedSlashCommand {
  name: string;
  args: string;
  def?: SlashCommandDef;
}

const COMMAND_ALIASES: Record<string, string> = {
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
  checklist: "todo",
};

export function parseSlashCommand(raw: string): ParsedSlashCommand | null {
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

export function filterSlashCommands(raw: string): SlashCommandDef[] {
  if (!raw.startsWith("/") || raw.includes("\n")) {
    return [];
  }
  const body = raw.slice(1);
  if (/\s/.test(body)) {
    return [];
  }
  const query = body.toLowerCase();
  return SLASH_COMMANDS.filter(
    (cmd) => cmd.name.startsWith(query) || cmd.description.toLowerCase().includes(query)
  );
}

export function parsePermissionArg(raw: string): PermissionMode | null {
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

export function parseThemeArg(raw: string): string | null {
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

export function parseSandboxArgs(
  raw: string
): { mode?: SandboxMode; network?: NetworkAccess } | null {
  let mode: SandboxMode | undefined;
  let network: NetworkAccess | undefined;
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

function parseSandboxModeArg(raw: string): SandboxMode | null {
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

function parseBareNetworkArg(raw: string): NetworkAccess | null {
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

function parseNetworkArg(raw: string): NetworkAccess | null {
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

export function parseCompactArgs(raw: string): {
  keepRecentTurns?: number;
  focus?: string;
} {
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
