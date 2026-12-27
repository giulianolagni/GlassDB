import type { Int64, TreeNodeSnapshot, TreeSnapshot } from "../types/glassdb";

export const NODE_HEIGHT = 66;
export const KEY_ROW_Y = 20;
export const KEY_ROW_HEIGHT = 26;
const LEVEL_GAP = 56;
const NODE_GAP = 28;
const MIN_WIDTH = 120;
const PADDING = 24;
const MAX_CELLS = 8;

export interface KeyCell {
  /** `null` marca as chaves omitidas. */
  key: Int64 | null;
  label: string;
  x: number;
  width: number;
}

export interface PlacedNode {
  node: TreeNodeSnapshot;
  x: number;
  y: number;
  width: number;
  cells: KeyCell[];
  /** Deslocamento horizontal da saída de cada filho. */
  slots: number[];
}

export interface TreeLayout {
  nodes: PlacedNode[];
  byId: Map<number, PlacedNode>;
  width: number;
  height: number;
}

function measure(node: TreeNodeSnapshot): PlacedNode {
  const total = node.keys.length;
  const indices: (number | null)[] =
    total <= MAX_CELLS
      ? node.keys.map((_, i) => i)
      : [0, 1, 2, 3, null, total - 3, total - 2, total - 1];
  const cells: KeyCell[] = indices.map((index) => {
    const key = index === null ? null : (node.keys[index] ?? null);
    const label = key === null ? `+${total - (MAX_CELLS - 1)}` : String(key);
    return { key, label, x: 0, width: Math.max(30, label.length * 7.5 + 12) };
  });
  const content = cells.reduce((sum, cell) => sum + cell.width, 0);
  const width = Math.max(MIN_WIDTH, content + 12);
  let x = (width - content) / 2;
  for (const cell of cells) {
    cell.x = x;
    x += cell.width;
  }
  const slots = node.children.map((_, child) => {
    if (child === total) return x;
    const at = indices.indexOf(child);
    const cell = cells[at >= 0 ? at : indices.indexOf(null)];
    if (!cell) return width / 2;
    return at >= 0 ? cell.x : cell.x + cell.width / 2;
  });
  return { node, x: 0, y: 0, width, cells, slots };
}

export function layoutTree(tree: TreeSnapshot): TreeLayout {
  const byId = new Map(tree.nodes.map((node) => [node.page_id, measure(node)]));
  const widths = new Map<number, number>();
  const children = new Map<number, number[]>();
  const seen = new Set<number>();

  // Largura de cada subárvore; `seen` protege contra ciclos após um crash.
  const subtree = (id: number): number => {
    const placed = byId.get(id);
    if (!placed) return 0;
    seen.add(id);
    const own = placed.node.children.filter((child) => byId.has(child) && !seen.has(child));
    own.forEach((child) => seen.add(child));
    children.set(id, own);
    const below =
      own.reduce((sum, child) => sum + subtree(child), 0) + NODE_GAP * Math.max(0, own.length - 1);
    const width = Math.max(placed.width, below);
    widths.set(id, width);
    return width;
  };

  const place = (id: number, left: number) => {
    const placed = byId.get(id);
    if (!placed) return;
    const width = widths.get(id) ?? placed.width;
    placed.x = left + (width - placed.width) / 2;
    placed.y = PADDING + placed.node.level * (NODE_HEIGHT + LEVEL_GAP);
    const own = children.get(id) ?? [];
    const below =
      own.reduce((sum, child) => sum + (widths.get(child) ?? 0), 0) +
      NODE_GAP * Math.max(0, own.length - 1);
    let x = left + (width - below) / 2;
    for (const child of own) {
      place(child, x);
      x += (widths.get(child) ?? 0) + NODE_GAP;
    }
  };

  // A raiz primeiro; nós inalcançáveis ficam à direita.
  let right = PADDING;
  for (const node of tree.nodes) {
    if (seen.has(node.page_id)) continue;
    const width = subtree(node.page_id);
    place(node.page_id, right);
    right += width + NODE_GAP;
  }

  return {
    nodes: [...byId.values()],
    byId,
    width: right - NODE_GAP + PADDING,
    height: PADDING * 2 + Math.max(1, tree.depth) * (NODE_HEIGHT + LEVEL_GAP) - LEVEL_GAP,
  };
}
