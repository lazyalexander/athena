export type PixelIconName =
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
  | "reset";

// Layered purple pixel palette for depth:
// P5 #2e1065 (obsidian plum)
// P4 #4c1d95 (royal deep violet)
// P3 #6d28d9 (vibrant violet)
// P2 #8b5cf6 (mid lavender)
// P1 #c4b5fd (soft lilac)
// P0 #f3e8ff (pale mist)
const PIXEL_RECTS: Record<PixelIconName, string> = {
  // 16x16 Redesigned Athena Symbol:
  // Symmetrical Aegis Diamond + Spear Crest + Twin Wings in 5 purple depths
  athena: `
    <rect x="7" y="1" width="2" height="2" fill="#2e1065"/>
    <rect x="6" y="3" width="4" height="2" fill="#4c1d95"/>
    <rect x="2" y="4" width="3" height="2" fill="#8b5cf6"/>
    <rect x="11" y="4" width="3" height="2" fill="#8b5cf6"/>
    <rect x="1" y="6" width="3" height="2" fill="#6d28d9"/>
    <rect x="12" y="6" width="3" height="2" fill="#6d28d9"/>
    <rect x="5" y="5" width="6" height="5" fill="#6d28d9"/>
    <rect x="6" y="5" width="4" height="2" fill="#c4b5fd"/>
    <rect x="4" y="7" width="8" height="4" fill="#4c1d95"/>
    <rect x="6" y="7" width="1" height="2" fill="#ffffff"/>
    <rect x="9" y="7" width="1" height="2" fill="#ffffff"/>
    <rect x="7" y="8" width="2" height="3" fill="#c4b5fd"/>
    <rect x="5" y="11" width="6" height="2" fill="#2e1065"/>
    <rect x="7" y="13" width="2" height="2" fill="#4c1d95"/>
  `,
  // 16x16 Pixel Folder
  folder: `
    <rect x="1" y="3" width="6" height="2" fill="#5b21b6"/>
    <rect x="1" y="5" width="14" height="9" fill="#c4b5fd"/>
    <rect x="1" y="5" width="14" height="1" fill="#4c1d95"/>
    <rect x="1" y="13" width="14" height="1" fill="#4c1d95"/>
    <rect x="1" y="5" width="1" height="9" fill="#4c1d95"/>
    <rect x="14" y="5" width="1" height="9" fill="#4c1d95"/>
    <rect x="3" y="7" width="10" height="2" fill="#ffffff"/>
  `,
  // 16x16 Pixel Speech Scroll
  chat: `
    <rect x="2" y="2" width="12" height="9" fill="#f5f0ff"/>
    <rect x="2" y="2" width="12" height="1" fill="#5b21b6"/>
    <rect x="2" y="10" width="12" height="1" fill="#5b21b6"/>
    <rect x="2" y="2" width="1" height="9" fill="#5b21b6"/>
    <rect x="13" y="2" width="1" height="9" fill="#5b21b6"/>
    <rect x="4" y="11" width="2" height="3" fill="#5b21b6"/>
    <rect x="6" y="11" width="2" height="2" fill="#f5f0ff"/>
    <rect x="4" y="5" width="8" height="1" fill="#7c3aed"/>
    <rect x="4" y="7" width="5" height="1" fill="#7c3aed"/>
  `,
  // 16x16 Pixel Padlock (locked)
  lock: `
    <rect x="5" y="2" width="6" height="2" fill="#5b21b6"/>
    <rect x="4" y="4" width="2" height="3" fill="#5b21b6"/>
    <rect x="10" y="4" width="2" height="3" fill="#5b21b6"/>
    <rect x="3" y="7" width="10" height="7" fill="#c4b5fd"/>
    <rect x="3" y="7" width="10" height="1" fill="#4c1d95"/>
    <rect x="3" y="13" width="10" height="1" fill="#4c1d95"/>
    <rect x="3" y="7" width="1" height="7" fill="#4c1d95"/>
    <rect x="12" y="7" width="1" height="7" fill="#4c1d95"/>
    <rect x="7" y="9" width="2" height="3" fill="#2e1065"/>
  `,
  // 16x16 Pixel Unlocked
  unlock: `
    <rect x="6" y="2" width="5" height="2" fill="#6d28d9"/>
    <rect x="10" y="4" width="2" height="3" fill="#6d28d9"/>
    <rect x="3" y="7" width="10" height="7" fill="#ede9fe"/>
    <rect x="3" y="7" width="10" height="1" fill="#6d28d9"/>
    <rect x="3" y="13" width="10" height="1" fill="#6d28d9"/>
    <rect x="3" y="7" width="1" height="7" fill="#6d28d9"/>
    <rect x="12" y="7" width="1" height="7" fill="#6d28d9"/>
    <rect x="7" y="9" width="2" height="3" fill="#4c1d95"/>
  `,
  // 16x16 Pixel Thread Lightning
  thread: `
    <rect x="8" y="1" width="4" height="2" fill="#8b5cf6"/>
    <rect x="6" y="3" width="4" height="2" fill="#7c3aed"/>
    <rect x="4" y="5" width="7" height="2" fill="#6d28d9"/>
    <rect x="7" y="7" width="5" height="2" fill="#5b21b6"/>
    <rect x="5" y="9" width="4" height="2" fill="#4c1d95"/>
    <rect x="4" y="11" width="3" height="3" fill="#2e1065"/>
  `,
  // 16x16 Pixel Shield (When Needed)
  shield: `
    <rect x="3" y="2" width="10" height="2" fill="#4c1d95"/>
    <rect x="2" y="4" width="12" height="5" fill="#7c3aed"/>
    <rect x="3" y="9" width="10" height="2" fill="#5b21b6"/>
    <rect x="5" y="11" width="6" height="2" fill="#4c1d95"/>
    <rect x="7" y="13" width="2" height="2" fill="#2e1065"/>
    <rect x="7" y="5" width="2" height="4" fill="#ffffff"/>
    <rect x="5" y="6" width="6" height="2" fill="#ffffff"/>
  `,
  // 16x16 Pixel Fast Bolt (Never)
  bolt: `
    <rect x="7" y="2" width="4" height="2" fill="#8b5cf6"/>
    <rect x="5" y="4" width="4" height="2" fill="#7c3aed"/>
    <rect x="4" y="6" width="8" height="2" fill="#6d28d9"/>
    <rect x="6" y="8" width="4" height="3" fill="#4c1d95"/>
    <rect x="5" y="11" width="3" height="3" fill="#2e1065"/>
  `,
  // 16x16 Pixel Guard Key (Always)
  guard: `
    <rect x="5" y="2" width="6" height="2" fill="#2e1065"/>
    <rect x="4" y="4" width="8" height="4" fill="#6d28d9"/>
    <rect x="7" y="8" width="2" height="6" fill="#4c1d95"/>
    <rect x="9" y="10" width="3" height="2" fill="#4c1d95"/>
    <rect x="9" y="13" width="2" height="1" fill="#4c1d95"/>
    <rect x="7" y="4" width="2" height="2" fill="#ffffff"/>
  `,
  // 16x16 Pixel File
  file: `
    <rect x="3" y="1" width="7" height="1" fill="#4c1d95"/>
    <rect x="10" y="2" width="2" height="2" fill="#8b5cf6"/>
    <rect x="3" y="2" width="7" height="12" fill="#ffffff"/>
    <rect x="10" y="4" width="3" height="10" fill="#f3e8ff"/>
    <rect x="3" y="1" width="1" height="14" fill="#4c1d95"/>
    <rect x="12" y="4" width="1" height="11" fill="#4c1d95"/>
    <rect x="3" y="14" width="10" height="1" fill="#4c1d95"/>
    <rect x="5" y="5" width="5" height="1" fill="#6d28d9"/>
    <rect x="5" y="8" width="6" height="1" fill="#6d28d9"/>
    <rect x="5" y="11" width="4" height="1" fill="#6d28d9"/>
  `,
  // 16x16 Pixel Quill / Write
  quill: `
    <rect x="10" y="2" width="4" height="3" fill="#8b5cf6"/>
    <rect x="8" y="4" width="4" height="3" fill="#6d28d9"/>
    <rect x="6" y="6" width="4" height="3" fill="#5b21b6"/>
    <rect x="4" y="8" width="4" height="3" fill="#4c1d95"/>
    <rect x="2" y="11" width="3" height="3" fill="#2e1065"/>
    <rect x="6" y="13" width="8" height="1" fill="#6d28d9"/>
  `,
  // 16x16 Pixel Hourglass / Clock
  clock: `
    <rect x="4" y="2" width="8" height="1" fill="#4c1d95"/>
    <rect x="4" y="13" width="8" height="1" fill="#4c1d95"/>
    <rect x="5" y="3" width="6" height="3" fill="#f3e8ff"/>
    <rect x="6" y="6" width="4" height="2" fill="#8b5cf6"/>
    <rect x="7" y="8" width="2" height="2" fill="#6d28d9"/>
    <rect x="5" y="10" width="6" height="3" fill="#c4b5fd"/>
  `,
  // 16x16 Pixel Sound Wave (Echo)
  wave: `
    <rect x="2" y="6" width="3" height="4" fill="#4c1d95"/>
    <rect x="5" y="4" width="2" height="8" fill="#6d28d9"/>
    <rect x="9" y="5" width="2" height="6" fill="#8b5cf6"/>
    <rect x="12" y="3" width="2" height="10" fill="#a78bfa"/>
  `,
  // 16x16 Pixel User Avatar
  user: `
    <rect x="5" y="2" width="6" height="6" fill="#c4b5fd"/>
    <rect x="5" y="2" width="6" height="2" fill="#4c1d95"/>
    <rect x="3" y="9" width="10" height="5" fill="#6d28d9"/>
    <rect x="4" y="10" width="8" height="4" fill="#ede9fe"/>
  `,
  // 16x16 Pixel Check
  check: `
    <rect x="11" y="4" width="2" height="2" fill="#16794c"/>
    <rect x="9" y="6" width="2" height="2" fill="#16794c"/>
    <rect x="7" y="8" width="2" height="2" fill="#16794c"/>
    <rect x="5" y="10" width="2" height="2" fill="#16794c"/>
    <rect x="3" y="8" width="2" height="2" fill="#16794c"/>
  `,
  // 16x16 Pixel Cross
  cross: `
    <rect x="3" y="3" width="2" height="2" fill="#be2847"/>
    <rect x="11" y="3" width="2" height="2" fill="#be2847"/>
    <rect x="5" y="5" width="2" height="2" fill="#be2847"/>
    <rect x="9" y="5" width="2" height="2" fill="#be2847"/>
    <rect x="7" y="7" width="2" height="2" fill="#be2847"/>
    <rect x="5" y="9" width="2" height="2" fill="#be2847"/>
    <rect x="9" y="9" width="2" height="2" fill="#be2847"/>
    <rect x="3" y="11" width="2" height="2" fill="#be2847"/>
    <rect x="11" y="11" width="2" height="2" fill="#be2847"/>
  `,
  // 16x16 Pixel Send Arrow
  send: `
    <rect x="2" y="7" width="8" height="2" fill="#ffffff"/>
    <rect x="8" y="3" width="2" height="2" fill="#ffffff"/>
    <rect x="10" y="5" width="2" height="2" fill="#ffffff"/>
    <rect x="12" y="7" width="2" height="2" fill="#ffffff"/>
    <rect x="10" y="9" width="2" height="2" fill="#ffffff"/>
    <rect x="8" y="11" width="2" height="2" fill="#ffffff"/>
  `,
  // 16x16 Pixel Reset
  reset: `
    <rect x="5" y="2" width="6" height="2" fill="#5b21b6"/>
    <rect x="3" y="4" width="2" height="4" fill="#5b21b6"/>
    <rect x="11" y="4" width="2" height="3" fill="#5b21b6"/>
    <rect x="9" y="6" width="5" height="2" fill="#5b21b6"/>
    <rect x="5" y="12" width="6" height="2" fill="#5b21b6"/>
    <rect x="11" y="9" width="2" height="3" fill="#5b21b6"/>
    <rect x="3" y="9" width="2" height="3" fill="#5b21b6"/>
  `,
};

export function createPixelIcon(name: PixelIconName, size = 16): SVGSVGElement {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("shape-rendering", "crispEdges");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("px-icon");
  svg.innerHTML = PIXEL_RECTS[name];
  return svg;
}

export function iconForTool(toolName: string): PixelIconName {
  switch (toolName) {
    case "list_files":
      return "folder";
    case "read_file":
      return "file";
    case "write_file":
      return "quill";
    case "unix_time":
      return "clock";
    case "echo":
      return "wave";
    default:
      return "thread";
  }
}
