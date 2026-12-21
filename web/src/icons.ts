export type AthenaSigilName =
  | "pallas"
  | "glaux"
  | "aegis"
  | "alchemical"
  | "parthenos";

export type PixelIconName =
  | AthenaSigilName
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

// CSS-variable-driven palette for 32x32 Athena sigils so theme changes recolor every pixel live.
const SIGIL_VAR_PALETTE: Record<string, string> = {
  "5": "var(--sigil-5)",
  "4": "var(--sigil-4)",
  "3": "var(--sigil-3)",
  "2": "var(--sigil-2)",
  "1": "var(--sigil-1)",
  w: "var(--sigil-w)",
  a: "var(--sigil-a)",
  b: "var(--sigil-b)",
  e: "var(--sigil-e)",
};

const SIGIL_SPRITES: Record<AthenaSigilName, readonly string[]> = {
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
    "................................",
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
    "................................",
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
    "................................",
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
    "................................",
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
    "................................",
  ],
};

// 16x16 UI icons using CSS theme variables so all icons follow theme changes seamlessly.
const UI_ICON_RECTS: Record<Exclude<PixelIconName, AthenaSigilName | "athena">, string> = {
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
  `,
};

let activeSigil: AthenaSigilName = "pallas";

export function getActiveSigil(): AthenaSigilName {
  return activeSigil;
}

export function setActiveSigil(sigil: AthenaSigilName): void {
  activeSigil = sigil;
}

function compileSpriteRects(rows: readonly string[]): string {
  const rects: string[] = [];
  for (let y = 0; y < rows.length; y++) {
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

function isSigilName(name: PixelIconName): name is AthenaSigilName {
  return (
    name === "pallas" ||
    name === "glaux" ||
    name === "aegis" ||
    name === "alchemical" ||
    name === "parthenos"
  );
}

export function createPixelIcon(name: PixelIconName, size = 16): SVGSVGElement {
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

export function iconForTool(toolName: string): PixelIconName {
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
