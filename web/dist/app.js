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
    name: "model",
    usage: "/model [ollama|anthropic|openai|deepseek|demo] [model]",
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
    name: "sandbox",
    usage: "/sandbox [ro|ws|off] [net:<denied|localhost|allowed>]",
    description: "Show or set macOS Seatbelt sandbox & network policy (alias: /sb)",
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
    description: "Switch UI and sigil color theme",
    takesArgs: true,
    needsLock: false
  },
  {
    name: "sigil",
    usage: "/sigil <pallas|glaux|aegis|nous|serpent>",
    description: "Switch Athena pixel crest symbol",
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
  del: "delete",
  rm: "delete",
  ps: "threads",
  abort: "stop",
  sk: "skill",
  sb: "sandbox"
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
function parseSigilArg(raw) {
  switch (raw.trim().toLowerCase()) {
    case "pallas":
    case "helmet":
      return "pallas";
    case "glaux":
    case "owl":
      return "glaux";
    case "aegis":
    case "shield":
      return "aegis";
    case "alchemical":
    case "nous":
      return "alchemical";
    case "parthenos":
    case "serpent":
      return "parthenos";
    default:
      return null;
  }
}

// ../../Desktop/athena/web/src/icons.ts
var SIGIL_VAR_PALETTE = {
  "5": "var(--sigil-5)",
  "4": "var(--sigil-4)",
  "3": "var(--sigil-3)",
  "2": "var(--sigil-2)",
  "1": "var(--sigil-1)",
  w: "var(--sigil-w)",
  a: "var(--sigil-a)",
  b: "var(--sigil-b)",
  e: "var(--sigil-e)"
};
var SIGIL_SPRITES = {
  glaux: [
    "................................",
    ".....bb.........................",
    "....b1w5.........55......55.....",
    "...b1w5.........543555555345....",
    "...b15..........532222222235....",
    "....5..........53211111111235...",
    ".b.............532w55111155w25..",
    "babb...........53w5ee5115ee5w5..",
    ".aabaa.........53w5ee5115ee5w5..",
    "..baa..........532w551ea155w25..",
    ".baba..........5432111aa111235..",
    ".a..b.........5543221111112235..",
    ".............54354321wwww12345..",
    "............54325421ww11ww1245..",
    "............53215321w1221w1235..",
    "...........543215321w1221w1235..",
    "...........5432553211wwww11235..",
    "...........5432543221111112235..",
    "...........5543543322111122335..",
    "............543554322211222345..",
    ".............54454332222223345..",
    "..............55.544332233445...",
    "..................5544334455....",
    ".................5a5.5555.5a5...",
    "................5ba5......5ab5..",
    ".........5555555555555555555555.",
    "........5abbbbbbbbbbbbbbbbbbbba5",
    ".........5555555555555555555555.",
    "................................",
    "................................",
    "................................",
    "................................"
  ],
  aegis: [
    "................................",
    "..............5555..............",
    "...........555bbbb555...........",
    ".........55bba4334abb55.........",
    ".......55ba4332ww2334ab55.......",
    "......5ba43b21133112b34ab5......",
    ".....5ba4321b211112b1234ab5.....",
    "....5ba432111b5555b111234ab5....",
    "...5ba43211b55433455b11234ab5...",
    "..5ba4321155432112345511234ab5..",
    "..5a4b211543215aa512345112b4a5..",
    ".5ba43b1543215a44a5123451b34ab5.",
    ".5b432b5432e55422455e2345b234b5.",
    ".5b432154325e54ww45e523451234b5.",
    ".5a43215432155322355123451234a5.",
    ".5a43215b43215a55a51234b51234a5.",
    ".5b432155b43215ee51234b551234b5.",
    ".5b4321155b4325555234b5511234b5.",
    ".5ba43b1115b43322334b5111b34ab5.",
    "..5a4b2111155bb44bb5511112b4a5..",
    "..5ba43211b1155555511b11234ab5..",
    "...5ba4321b2111111112b1234ab5...",
    "....5ba43b21112ww21112b34ab5....",
    ".....5ba433211wwww112334ab5.....",
    "......5ba44332211223344ab5......",
    ".......55ba4433223344ab55.......",
    ".........55bba4444abb55.........",
    "...........555bbbb555...........",
    "..............5555..............",
    "................................",
    "................................",
    "................................"
  ],
  pallas: [
    "........55......................",
    ".......5ew5....555555555........",
    "......5eww5..5511wwww11255......",
    "......5ebw5.511ww2211112235.....",
    ".......545.51w22332221112345....",
    ".......5a551w332223322112345....",
    ".......5b55w3321112332222345....",
    ".......5a55w4321111233323345....",
    ".......5a5.5543221122333445.....",
    ".......5a5..55443222334455......",
    ".......5a5.55baaaaaaaaaab5......",
    ".......5a55432111111223445......",
    ".......5a54321wwwwww112345......",
    ".......5a5321ww22221112345......",
    ".......5a5321w233322112345......",
    ".......5a53215555522112345......",
    ".......5a53255...552112345......",
    ".......5a5325.....53212345......",
    ".......5a532155...53212345......",
    ".......5a5432125..532123455.....",
    ".......5a54321235.5321234545....",
    ".......5a543212345543223455.....",
    ".......5a5.543223455432345......",
    ".......5a5..5432234554345.......",
    ".......5a5...5432235.555........",
    ".......5a5....54325.............",
    ".......5a5.....545..............",
    ".......5b5......5...............",
    ".......5a5......................",
    ".......555......................",
    "................................",
    "................................"
  ],
  alchemical: [
    "................................",
    "...............55...............",
    "..............5ee5..............",
    ".............5eww5..............",
    ".......55....5eww5....55........",
    "......5125....545....5215.......",
    ".....52115...5baa5...51125......",
    ".....532115.5bawwab5.511235.....",
    ".....54321155baeeab55112345.....",
    "......54321113211231112345......",
    ".......54322112ww21122345.......",
    "........5543221ww1223455........",
    "..........554332233455..........",
    "............55444455............",
    ".........555...55...555.........",
    "........52115.5ba5.51125........",
    ".......53215..5ba5..51235.......",
    ".......543255.5ba5.552345.......",
    "........5432255ba5522345........",
    ".........554322ba223455.........",
    "...........5543ba3455...........",
    "............543ba345............",
    ".........55555.ba.55555.........",
    "........5321255ba5521235........",
    ".........543222ba222345.........",
    "..........555..55..555..........",
    "..............5ba5..............",
    ".............5bww5..............",
    ".............5baa5..............",
    "..............555...............",
    "................................",
    "................................"
  ],
  parthenos: [
    "................................",
    "...............55...............",
    "..............5ew5..............",
    "............55eww55.............",
    "...........51wweww15............",
    "..........5211eww1125...........",
    ".........554321ee123455.........",
    ".......55ba5543553455ab55.......",
    "......5ba1b5..5445..5b1ab5......",
    ".....5baab5..543345..5baab5.....",
    "....5ba1b5..54322345..5b1ab5....",
    "....5baa5..54e2ww2e45..5aab5....",
    "...5ba1b5..5432112345..5b1ab5...",
    "...5baab5...554323455...5baab5..",
    "...5baa5......543235....5aab5...",
    "...5ba1b5.....5432235...5b1ab5..",
    "....5baa5....543212345..5aab5...",
    "....5ba1b5..5432112345..5b1ab5..",
    ".....5baab5.543223455...5baab5..",
    ".....5baa5..554322345...5aab5...",
    "......5ba1b5..54322345.5b1ab5...",
    "......5baab5..54321235.5baab5...",
    ".......5baa5.54321235.5aab5.....",
    ".......55ab5.5432235..5ba55.....",
    "........5ba5..54335...5ab5......",
    ".........5ba5554345555ab5.......",
    "..........5ba55445555ab5........",
    "...........5ba555555ab5.........",
    "............5ba5555ab5..........",
    ".............55baab55...........",
    "...............5555.............",
    "................................"
  ]
};
var UI_ICON_RECTS = {
  folder: `
    <rect x="1" y="3" width="6" height="2" fill="var(--p-4)"/>
    <rect x="1" y="5" width="14" height="9" fill="var(--p-1)"/>
    <rect x="1" y="5" width="14" height="1" fill="var(--p-4)"/>
    <rect x="1" y="13" width="14" height="1" fill="var(--p-4)"/>
    <rect x="1" y="5" width="1" height="9" fill="var(--p-4)"/>
    <rect x="14" y="5" width="1" height="9" fill="var(--p-4)"/>
    <rect x="3" y="7" width="10" height="2" fill="var(--surface)"/>
  `,
  chat: `
    <rect x="2" y="2" width="12" height="9" fill="var(--surface-well)"/>
    <rect x="2" y="2" width="12" height="1" fill="var(--p-4)"/>
    <rect x="2" y="10" width="12" height="1" fill="var(--p-4)"/>
    <rect x="2" y="2" width="1" height="9" fill="var(--p-4)"/>
    <rect x="13" y="2" width="1" height="9" fill="var(--p-4)"/>
    <rect x="4" y="11" width="2" height="3" fill="var(--p-4)"/>
    <rect x="6" y="11" width="2" height="2" fill="var(--surface-well)"/>
    <rect x="4" y="5" width="8" height="1" fill="var(--p-3)"/>
    <rect x="4" y="7" width="5" height="1" fill="var(--p-3)"/>
  `,
  lock: `
    <rect x="5" y="2" width="6" height="2" fill="var(--p-4)"/>
    <rect x="4" y="4" width="2" height="3" fill="var(--p-4)"/>
    <rect x="10" y="4" width="2" height="3" fill="var(--p-4)"/>
    <rect x="3" y="7" width="10" height="7" fill="var(--p-1)"/>
    <rect x="3" y="7" width="10" height="1" fill="var(--p-4)"/>
    <rect x="3" y="13" width="10" height="1" fill="var(--p-4)"/>
    <rect x="3" y="7" width="1" height="7" fill="var(--p-4)"/>
    <rect x="12" y="7" width="1" height="7" fill="var(--p-4)"/>
    <rect x="7" y="9" width="2" height="3" fill="var(--p-5)"/>
  `,
  unlock: `
    <rect x="6" y="2" width="5" height="2" fill="var(--p-3)"/>
    <rect x="10" y="4" width="2" height="3" fill="var(--p-3)"/>
    <rect x="3" y="7" width="10" height="7" fill="var(--p-mist)"/>
    <rect x="3" y="7" width="10" height="1" fill="var(--p-3)"/>
    <rect x="3" y="13" width="10" height="1" fill="var(--p-3)"/>
    <rect x="3" y="7" width="1" height="7" fill="var(--p-3)"/>
    <rect x="12" y="7" width="1" height="7" fill="var(--p-3)"/>
    <rect x="7" y="9" width="2" height="3" fill="var(--p-4)"/>
  `,
  thread: `
    <rect x="8" y="1" width="4" height="2" fill="var(--p-2)"/>
    <rect x="6" y="3" width="4" height="2" fill="var(--p-3)"/>
    <rect x="4" y="5" width="7" height="2" fill="var(--p-3)"/>
    <rect x="7" y="7" width="5" height="2" fill="var(--p-4)"/>
    <rect x="5" y="9" width="4" height="2" fill="var(--p-4)"/>
    <rect x="4" y="11" width="3" height="3" fill="var(--p-5)"/>
  `,
  shield: `
    <rect x="3" y="2" width="10" height="2" fill="var(--p-4)"/>
    <rect x="2" y="4" width="12" height="5" fill="var(--p-3)"/>
    <rect x="3" y="9" width="10" height="2" fill="var(--p-4)"/>
    <rect x="5" y="11" width="6" height="2" fill="var(--p-4)"/>
    <rect x="7" y="13" width="2" height="2" fill="var(--p-5)"/>
    <rect x="7" y="5" width="2" height="4" fill="var(--surface)"/>
    <rect x="5" y="6" width="6" height="2" fill="var(--surface)"/>
  `,
  bolt: `
    <rect x="7" y="2" width="4" height="2" fill="var(--p-2)"/>
    <rect x="5" y="4" width="4" height="2" fill="var(--p-3)"/>
    <rect x="4" y="6" width="8" height="2" fill="var(--p-3)"/>
    <rect x="6" y="8" width="4" height="3" fill="var(--p-4)"/>
    <rect x="5" y="11" width="3" height="3" fill="var(--p-5)"/>
  `,
  guard: `
    <rect x="5" y="2" width="6" height="2" fill="var(--p-5)"/>
    <rect x="4" y="4" width="8" height="4" fill="var(--p-3)"/>
    <rect x="7" y="8" width="2" height="6" fill="var(--p-4)"/>
    <rect x="9" y="10" width="3" height="2" fill="var(--p-4)"/>
    <rect x="9" y="13" width="2" height="1" fill="var(--p-4)"/>
    <rect x="7" y="4" width="2" height="2" fill="var(--surface)"/>
  `,
  file: `
    <rect x="3" y="1" width="7" height="1" fill="var(--p-4)"/>
    <rect x="10" y="2" width="2" height="2" fill="var(--p-2)"/>
    <rect x="3" y="2" width="7" height="12" fill="var(--surface)"/>
    <rect x="10" y="4" width="3" height="10" fill="var(--p-mist)"/>
    <rect x="3" y="1" width="1" height="14" fill="var(--p-4)"/>
    <rect x="12" y="4" width="1" height="11" fill="var(--p-4)"/>
    <rect x="3" y="14" width="10" height="1" fill="var(--p-4)"/>
    <rect x="5" y="5" width="5" height="1" fill="var(--p-3)"/>
    <rect x="5" y="8" width="6" height="1" fill="var(--p-3)"/>
    <rect x="5" y="11" width="4" height="1" fill="var(--p-3)"/>
  `,
  quill: `
    <rect x="10" y="2" width="4" height="3" fill="var(--p-2)"/>
    <rect x="8" y="4" width="4" height="3" fill="var(--p-3)"/>
    <rect x="6" y="6" width="4" height="3" fill="var(--p-4)"/>
    <rect x="4" y="8" width="4" height="3" fill="var(--p-4)"/>
    <rect x="2" y="11" width="3" height="3" fill="var(--p-5)"/>
    <rect x="6" y="13" width="8" height="1" fill="var(--p-3)"/>
  `,
  clock: `
    <rect x="4" y="2" width="8" height="1" fill="var(--p-4)"/>
    <rect x="4" y="13" width="8" height="1" fill="var(--p-4)"/>
    <rect x="5" y="3" width="6" height="3" fill="var(--p-mist)"/>
    <rect x="6" y="6" width="4" height="2" fill="var(--p-2)"/>
    <rect x="7" y="8" width="2" height="2" fill="var(--p-3)"/>
    <rect x="5" y="10" width="6" height="3" fill="var(--p-1)"/>
  `,
  wave: `
    <rect x="2" y="6" width="3" height="4" fill="var(--p-4)"/>
    <rect x="5" y="4" width="2" height="8" fill="var(--p-3)"/>
    <rect x="9" y="5" width="2" height="6" fill="var(--p-2)"/>
    <rect x="12" y="3" width="2" height="10" fill="var(--p-1)"/>
  `,
  user: `
    <rect x="5" y="2" width="6" height="6" fill="var(--p-1)"/>
    <rect x="5" y="2" width="6" height="2" fill="var(--p-4)"/>
    <rect x="3" y="9" width="10" height="5" fill="var(--p-3)"/>
    <rect x="4" y="10" width="8" height="4" fill="var(--p-lilac)"/>
  `,
  check: `
    <rect x="11" y="4" width="2" height="2" fill="var(--ok)"/>
    <rect x="9" y="6" width="2" height="2" fill="var(--ok)"/>
    <rect x="7" y="8" width="2" height="2" fill="var(--ok)"/>
    <rect x="5" y="10" width="2" height="2" fill="var(--ok)"/>
    <rect x="3" y="8" width="2" height="2" fill="var(--ok)"/>
  `,
  cross: `
    <rect x="3" y="3" width="2" height="2" fill="var(--err)"/>
    <rect x="11" y="3" width="2" height="2" fill="var(--err)"/>
    <rect x="5" y="5" width="2" height="2" fill="var(--err)"/>
    <rect x="9" y="5" width="2" height="2" fill="var(--err)"/>
    <rect x="7" y="7" width="2" height="2" fill="var(--err)"/>
    <rect x="5" y="9" width="2" height="2" fill="var(--err)"/>
    <rect x="9" y="9" width="2" height="2" fill="var(--err)"/>
    <rect x="3" y="11" width="2" height="2" fill="var(--err)"/>
    <rect x="11" y="11" width="2" height="2" fill="var(--err)"/>
  `,
  send: `
    <rect x="2" y="7" width="8" height="2" fill="var(--btn-primary-fg)"/>
    <rect x="8" y="3" width="2" height="2" fill="var(--btn-primary-fg)"/>
    <rect x="10" y="5" width="2" height="2" fill="var(--btn-primary-fg)"/>
    <rect x="12" y="7" width="2" height="2" fill="var(--btn-primary-fg)"/>
    <rect x="10" y="9" width="2" height="2" fill="var(--btn-primary-fg)"/>
    <rect x="8" y="11" width="2" height="2" fill="var(--btn-primary-fg)"/>
  `,
  reset: `
    <rect x="5" y="2" width="6" height="2" fill="var(--p-4)"/>
    <rect x="3" y="4" width="2" height="4" fill="var(--p-4)"/>
    <rect x="11" y="4" width="2" height="3" fill="var(--p-4)"/>
    <rect x="9" y="6" width="5" height="2" fill="var(--p-4)"/>
    <rect x="5" y="12" width="6" height="2" fill="var(--p-4)"/>
    <rect x="11" y="9" width="2" height="3" fill="var(--p-4)"/>
    <rect x="3" y="9" width="2" height="3" fill="var(--p-4)"/>
  `
};
var activeSigil = "pallas";
function setActiveSigil(sigil) {
  activeSigil = sigil;
}
function compileSpriteRects(rows) {
  const rects = [];
  for (let y = 0;y < rows.length; y++) {
    const row = rows[y];
    if (!row) {
      continue;
    }
    let x = 0;
    while (x < row.length) {
      const ch = row[x];
      if (!ch || ch === ".") {
        x++;
        continue;
      }
      let end = x + 1;
      while (end < row.length && row[end] === ch) {
        end++;
      }
      const fill = SIGIL_VAR_PALETTE[ch] ?? "var(--sigil-3)";
      rects.push(`<rect x="${x}" y="${y}" width="${end - x}" height="1" fill="${fill}"/>`);
      x = end;
    }
  }
  return rects.join("");
}
function isSigilName(name) {
  return name === "pallas" || name === "glaux" || name === "aegis" || name === "alchemical" || name === "parthenos";
}
function createPixelIcon(name, size = 16) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("shape-rendering", "crispEdges");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("px-icon");
  if (name === "athena" || isSigilName(name)) {
    const sigil = name === "athena" ? activeSigil : name;
    const sprite = SIGIL_SPRITES[sigil] ?? SIGIL_SPRITES.pallas;
    svg.setAttribute("viewBox", "0 0 32 32");
    svg.classList.add("px-sigil");
    svg.innerHTML = compileSpriteRects(sprite);
  } else {
    svg.setAttribute("viewBox", "0 0 16 16");
    svg.innerHTML = UI_ICON_RECTS[name] ?? "";
  }
  return svg;
}
function iconForTool(toolName) {
  switch (toolName) {
    case "list_files":
    case "find_files":
      return "folder";
    case "read_file":
    case "grep_files":
      return "file";
    case "write_file":
    case "edit_file":
      return "quill";
    case "delete_file":
      return "cross";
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
  const res = await fetch("/providers");
  if (!res.ok) {
    await parseErrorOrThrow(res);
  }
  const data = await res.json();
  return data.providers;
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
var CLIENT_STORAGE_KEY = "athena_tab_client_id";
var SESSION_STORAGE_KEY = "athena_tab_session_id";
var THEME_STORAGE_KEY = "athena_ui_theme";
var SIGIL_STORAGE_KEY = "athena_ui_sigil";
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
var lockRetryBtn = requireEl("lock-retry-btn");
var timeline = requireEl("timeline");
var emptyState = requireEl("empty-state");
var slashMenu = requireEl("slash-menu");
var form = requireEl("prompt-form");
var inputEl = requireEl("prompt-input");
var sendBtn = requireEl("send-btn");
var workspaces = [];
var sessions = [];
var currentTools = [];
var activeWorkspaceId = "ws-1";
var activeSessionId = window.sessionStorage.getItem(SESSION_STORAGE_KEY) ?? "sess-1";
var activeSource = null;
var lockedByOther = null;
var currentPermissionMode = "when_necessary";
var currentSandboxMode = "workspace_write";
var currentNetworkAccess = "denied";
var currentProvider = "demo";
var currentModel = "demo";
var currentActiveSkills = [];
var currentSigil = "pallas";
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
}
function applySigil(sigil) {
  currentSigil = sigil;
  setActiveSigil(sigil);
  window.localStorage.setItem(SIGIL_STORAGE_KEY, sigil);
  hydrateStaticIcons();
  for (const slot of document.querySelectorAll(".role-agent")) {
    slot.replaceChildren(createPixelIcon("athena", 15), document.createTextNode("ATHENA"));
  }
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
function updateSubbarMeta() {
  const skillsTag = currentActiveSkills.length > 0 ? ` · ${currentActiveSkills.length} skill${currentActiveSkills.length === 1 ? "" : "s"}` : "";
  const sbShort = currentSandboxMode === "read_only" ? "ro" : currentSandboxMode === "workspace_write" ? "ws" : "off";
  sessionMetaSub.textContent = `${currentProvider}:${currentModel} · perm: ${currentPermissionMode} · sb: ${sbShort}/${currentNetworkAccess} · ${currentTools.length} tools${skillsTag}`;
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
    inputEl.placeholder = "Message Athena or type /help for commands... (Enter to send)";
    const open = activeSource?.readyState === EventSource.OPEN;
    statusDot.dataset.state = open ? "online" : "offline";
    statusText.textContent = open ? "ONLINE" : "SYNC...";
  }
  updateSubmitState();
}
function updateSubmitState() {
  sendBtn.disabled = submittingPrompt || activeTurnOps.size > 0;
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
  root.className = "turn-card";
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
  const stepsEl = document.createElement("div");
  stepsEl.className = "turn-steps";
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
  root.append(userRow, stepsEl, assistantRow);
  timeline.appendChild(root);
  const card = {
    opId,
    root,
    stepsEl,
    replyEl,
    statusEl,
    reasoningBoxes: new Map(),
    streamedText: "",
    streamedReasoning: new Map()
  };
  turns.set(opId, card);
  scrollToBottom();
  return card;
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
  scrollToBottom();
}
function appendCommandOutputDelta(card, step, callId, stream, chunk) {
  const existing = Array.from(card.stepsEl.children).find((el) => el.dataset?.cmdStream === callId);
  let pre;
  if (existing) {
    pre = existing.querySelector("pre");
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
  card.stepsEl.appendChild(box);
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
    clearTimeline();
    return;
  }
  clearTimeline();
  let currentCard = null;
  let histIdx = 0;
  for (const entry of normalizedEntries) {
    if (entry.kind === "model_switch") {
      appendNoticeCard("MODEL SWITCHED", `${entry.from_provider}:${entry.from_model} -> ${entry.to_provider}:${entry.to_model}`);
      continue;
    }
    if (entry.kind === "permission_change") {
      appendNoticeCard("PERMISSION UPDATED", `Permission mode set to: ${entry.mode}`);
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
        currentCard.replyEl.textContent = msg.content;
      }
    } else if (msg.role === "tool" && currentCard) {
      appendStepLine(currentCard, "check", `${msg.tool_name ?? "result"}`, msg.content, "ok");
    }
  }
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
  inputEl.focus();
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

Switch: /model <provider> [model_name]`);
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
    case "sigil": {
      if (!parsed.args) {
        appendNoticeCard("ATHENA SIGIL", `Current: ${currentSigil}
Options: pallas | glaux | aegis | nous | serpent`);
        return true;
      }
      const sigil = parseSigilArg(parsed.args);
      if (!sigil) {
        appendNoticeCard("UNKNOWN SIGIL", `Unknown sigil '${parsed.args}'. Use: pallas, glaux, aegis, nous, serpent`, true);
        return true;
      }
      applySigil(sigil);
      appendNoticeCard("SIGIL SWITCHED", `Active Athena sigil: ${sigil}`);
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
      currentProvider = event.provider;
      currentModel = event.model;
      currentTools = event.tools;
      updateSubbarMeta();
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
        card.replyEl.textContent = card.streamedText;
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
        card.streamedText = "";
        card.replyEl.textContent = "";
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
      card.statusEl.textContent = `${event.steps} STEP${event.steps === 1 ? "" : "S"} · ${event.stop_reason.toUpperCase()}`;
      card.replyEl.textContent = event.reply || `(stopped: ${event.stop_reason})`;
      scrollToBottom();
      break;
    }
    case "session_reset": {
      clearTimeline();
      break;
    }
    case "error": {
      if (event.op_id && activeTurnOps.has(event.op_id)) {
        activeTurnOps.delete(event.op_id);
        updateSubmitState();
      }
      if (event.op_id) {
        const card = ensureTurnCard(event.op_id);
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
  clearTimeline();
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
  renderSlashMenu();
});
inputEl.addEventListener("keydown", (e) => {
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
var savedSigil = window.localStorage.getItem(SIGIL_STORAGE_KEY);
applySigil((savedSigil ? parseSigilArg(savedSigil) : null) ?? "pallas");
bootstrap();
