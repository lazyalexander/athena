export type IconName =
  | "athena"
  | "folder"
  | "chat"
  | "lock"
  | "unlock"
  | "thread"
  | "shield"
  | "bolt"
  | "guard"
  | "file"
  | "quill"
  | "clock"
  | "wave"
  | "user"
  | "check"
  | "cross"
  | "send"
  | "reset"
  | "search"
  | "terminal"
  | "stop"
  | "theme";

export type PixelIconName = IconName;

// Crisp 6-fold geometric snowflake emblem (vector, stroke-based, theme-tinted).
const ATHENA_SNOWFLAKE_SVG = `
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

// Crisp 24x24 geometric line icons harmonized with the rosette mark.
const VECTOR_ICONS: Record<Exclude<IconName, "athena">, string> = {
  folder:
    '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2.2h7.5A2.5 2.5 0 0 1 21 9.7v7.8a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 17.5z" />',
  chat:
    '<path d="M4.5 6.8A2.8 2.8 0 0 1 7.3 4h9.4a2.8 2.8 0 0 1 2.8 2.8v6.4a2.8 2.8 0 0 1-2.8 2.8H11l-4.2 3.4a.5.5 0 0 1-.8-.4V16h-.7a2.8 2.8 0 0 1-2.8-2.8z" transform="translate(1 0)" />',
  lock:
    '<rect x="5" y="10.5" width="14" height="9.5" rx="2.5" /><path d="M8.5 10.5V7.8a3.5 3.5 0 1 1 7 0v2.7" />',
  unlock:
    '<rect x="5" y="10.5" width="14" height="9.5" rx="2.5" /><path d="M8.5 10.5V7.8a3.5 3.5 0 0 1 6.4-2" />',
  thread:
    '<circle cx="12" cy="12" r="7.5" opacity="0.3" /><path d="M12 4.5a7.5 7.5 0 0 1 7.5 7.5M12 19.5a7.5 7.5 0 0 1-7.5-7.5" /><circle cx="12" cy="12" r="2" />',
  shield:
    '<path d="M12 3.2 19.2 6v5.4c0 4.6-3.1 7.8-7.2 9.4-4.1-1.6-7.2-4.8-7.2-9.4V6z" />',
  guard:
    '<path d="M12 3.2 19.2 6v5.4c0 4.6-3.1 7.8-7.2 9.4-4.1-1.6-7.2-4.8-7.2-9.4V6z" /><path d="m9.2 12 1.9 1.9 3.7-3.8" />',
  bolt:
    '<polygon points="13.2,2.8 5.8,13 11.4,13 10.8,21.2 18.2,11 12.6,11" />',
  file:
    '<path d="M6.5 3.5h7.2L18 7.8v10.7a2 2 0 0 1-2 2H6.5a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2z" /><path d="M13.5 3.5v4.5H18" />',
  quill:
    '<path d="m14.8 4.8 4.4 4.4-9.8 9.8-4.7 1 1-4.7z" /><path d="m12.8 6.8 4.4 4.4" />',
  clock:
    '<circle cx="12" cy="12" r="8.2" /><path d="M12 7.5v4.8l3.2 1.8" />',
  wave:
    '<path d="M3 12c2-4 4-4 6 0s4 4 6 0 4-4 6 0" />',
  user:
    '<circle cx="12" cy="8.2" r="3.6" /><path d="M5.2 19.5c.8-3.4 3.4-5.2 6.8-5.2s6 1.8 6.8 5.2" />',
  check:
    '<path d="m5.5 12.4 4.2 4.2 8.8-9.2" />',
  cross:
    '<path d="M6.5 6.5 17.5 17.5M17.5 6.5 6.5 17.5" />',
  send:
    '<path d="M12 19.5V5.2" /><path d="m6.2 10.8 5.8-5.8 5.8 5.8" />',
  reset:
    '<path d="M5.5 10.5a7 7 0 1 1 .8 6" /><path d="M5.5 5.8v4.7h4.7" />',
  search:
    '<circle cx="10.8" cy="10.8" r="6" /><path d="m15.3 15.3 4.2 4.2" />',
  terminal:
    '<rect x="3.5" y="4.8" width="17" height="14.4" rx="2.6" /><path d="m7.6 10 2.6 2.2-2.6 2.2M12.2 14.5h4" />',
  stop:
    '<rect x="6.5" y="6.5" width="11" height="11" rx="2.5" fill="currentColor" fill-opacity="0.16" />',
  theme:
    '<circle cx="12" cy="12" r="4" /><path d="M12 3v2.2M12 18.8V21M3 12h2.2M18.8 12H21M5.6 5.6l1.6 1.6M16.8 16.8l1.6 1.6M18.4 5.6l-1.6 1.6M7.2 16.8l-1.6 1.6" />',
};

export function createPixelIcon(name: IconName, size = 16): SVGSVGElement {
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

export function iconForTool(toolName: string): IconName {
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
