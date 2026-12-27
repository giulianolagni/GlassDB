import { useEffect, useMemo, useRef, useState, type PointerEvent } from "react";
import type { Highlights } from "../lib/replay";
import {
  KEY_ROW_HEIGHT,
  KEY_ROW_Y,
  NODE_HEIGHT,
  layoutTree,
  type PlacedNode,
} from "../lib/treeLayout";
import type { TreeSnapshot } from "../types/glassdb";

interface Props {
  tree: TreeSnapshot;
  highlights: Highlights | null;
  selectedPage: number | null;
  emptyText: string;
  onSelectPage: (pageId: number) => void;
}

const MIN_ZOOM = 0.15;
const MAX_ZOOM = 2;
const clampZoom = (zoom: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom));

export function BTreeVisualizer({ tree, highlights, selectedPage, emptyText, onSelectPage }: Props) {
  const layout = useMemo(() => layoutTree(tree), [tree]);
  const [zoom, setZoom] = useState(1);
  const scroller = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null);

  // Mantém à vista o nó do passo atual.
  const focus = [...(highlights?.active ?? [])].filter((id) => layout.byId.has(id)).join();
  useEffect(() => {
    const box = scroller.current;
    const ids = focus ? focus.split(",").map(Number) : [tree.root_page_id];
    const placed = ids.flatMap((id) => layout.byId.get(id) ?? []);
    if (!box || placed.length === 0) return;
    const middle = (values: number[]) => (Math.min(...values) + Math.max(...values)) / 2;
    const x = middle(placed.map((p) => p.x + p.width / 2));
    const y = middle(placed.map((p) => p.y + NODE_HEIGHT / 2));
    const left = x * zoom - box.clientWidth / 2;
    const top = y * zoom - box.clientHeight / 2;
    box.scrollTo({ left, top, behavior: "smooth" });
  }, [focus, layout, tree.root_page_id, zoom]);

  if (tree.nodes.length === 0) {
    return (
      <div
        data-testid="btree-empty"
        className="flex h-72 items-center justify-center px-6 text-center text-sm text-slate-400"
      >
        {emptyText}
      </div>
    );
  }

  const missing = highlights
    ? [...new Set([...highlights.split, ...highlights.merged])].filter((id) => !layout.byId.has(id))
    : [];

  const startDrag = (event: PointerEvent<HTMLDivElement>) => {
    const box = scroller.current;
    if (!box || event.pointerType !== "mouse" || (event.target as Element).closest("[role=button]")) {
      return;
    }
    drag.current = {
      x: event.clientX,
      y: event.clientY,
      left: box.scrollLeft,
      top: box.scrollTop,
    };
    box.setPointerCapture(event.pointerId);
  };
  const moveDrag = (event: PointerEvent<HTMLDivElement>) => {
    const from = drag.current;
    const box = scroller.current;
    if (!from || !box) return;
    box.scrollLeft = from.left - (event.clientX - from.x);
    box.scrollTop = from.top - (event.clientY - from.y);
  };
  const fit = () => {
    const box = scroller.current;
    if (box) setZoom(clampZoom(Math.min(1, box.clientWidth / layout.width)));
  };

  return (
    <div>
      <div className="flex flex-wrap items-center justify-end gap-2 px-3 pt-2 font-mono text-xs">
        {missing.length > 0 && (
          <span className="mr-auto text-slate-400">
            Fora desta versão da árvore: {missing.map((id) => `#${id}`).join(", ")}
          </span>
        )}
        <button className="btn" aria-label="Diminuir zoom" onClick={() => setZoom(clampZoom(zoom / 1.25))}>
          −
        </button>
        <span className="w-10 text-center text-slate-400">{Math.round(zoom * 100)}%</span>
        <button className="btn" aria-label="Aumentar zoom" onClick={() => setZoom(clampZoom(zoom * 1.25))}>
          +
        </button>
        <button className="btn" onClick={fit}>
          Ajustar
        </button>
      </div>
      <div
        ref={scroller}
        className="h-[26rem] cursor-grab overflow-auto active:cursor-grabbing"
        onPointerDown={startDrag}
        onPointerMove={moveDrag}
        onPointerUp={() => (drag.current = null)}
        onPointerCancel={() => (drag.current = null)}
      >
        <svg
          data-testid="btree-svg"
          className="mx-auto block font-mono select-none"
          width={layout.width * zoom}
          height={layout.height * zoom}
          viewBox={`0 0 ${layout.width} ${layout.height}`}
          aria-label="Árvore B+"
        >
          <defs>
            <marker id="next-leaf" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto">
              <path d="M0 0 L8 4 L0 8 z" className="fill-cyan-600" />
            </marker>
          </defs>
          {layout.nodes.flatMap((parent) =>
            parent.node.children.map((childId, slot) => {
              const child = layout.byId.get(childId);
              if (!child) return null;
              const x1 = parent.x + (parent.slots[slot] ?? parent.width / 2);
              const y1 = parent.y + KEY_ROW_Y + KEY_ROW_HEIGHT;
              const x2 = child.x + child.width / 2;
              const onPath = highlights?.visited.has(childId) && highlights.visited.has(parent.node.page_id);
              return (
                <path
                  key={`${parent.node.page_id}-${slot}`}
                  d={`M${x1} ${y1} C${x1} ${y1 + 32} ${x2} ${child.y - 32} ${x2} ${child.y}`}
                  fill="none"
                  className={onPath ? "stroke-emerald-500" : "stroke-slate-600"}
                  strokeWidth={onPath ? 2 : 1}
                />
              );
            }),
          )}
          {layout.nodes.map((from) => {
            const to = layout.byId.get(from.node.next_leaf_page_id);
            if (from.node.node_type !== "LEAF" || !to) return null;
            const onPath =
              highlights?.visited.has(from.node.page_id) && highlights.visited.has(to.node.page_id);
            return (
              <line
                key={`next-${from.node.page_id}`}
                data-testid="leaf-link"
                data-on-path={onPath ?? false}
                x1={from.x + from.width}
                y1={from.y + KEY_ROW_Y + KEY_ROW_HEIGHT / 2}
                x2={to.x}
                y2={to.y + KEY_ROW_Y + KEY_ROW_HEIGHT / 2}
                className={onPath ? "stroke-emerald-400" : "stroke-cyan-600"}
                strokeWidth={onPath ? 2 : 1}
                strokeDasharray="4 3"
                markerEnd="url(#next-leaf)"
              />
            );
          })}
          {layout.nodes.map((placed) => (
            <Node
              key={placed.node.page_id}
              placed={placed}
              highlights={highlights}
              selected={selectedPage === placed.node.page_id}
              onSelect={onSelectPage}
            />
          ))}
        </svg>
      </div>
    </div>
  );
}

function outline(id: number, highlights: Highlights | null): string {
  if (highlights?.merged.has(id)) return "stroke-red-400";
  if (highlights?.split.has(id)) return "stroke-amber-400";
  if (highlights?.visited.has(id)) return "stroke-emerald-500";
  return "stroke-slate-600";
}

function Node({
  placed,
  highlights,
  selected,
  onSelect,
}: {
  placed: PlacedNode;
  highlights: Highlights | null;
  selected: boolean;
  onSelect: (pageId: number) => void;
}) {
  const { node, width, cells } = placed;
  const leaf = node.node_type === "LEAF";
  const active = highlights?.active.has(node.page_id) ?? false;
  const split = highlights?.split.has(node.page_id) ?? false;
  const count = `${node.entries.length} ${node.entries.length === 1 ? "linha" : "linhas"}`;
  const first = node.entries[0]?.preview ?? "";
  const room = Math.floor((width - 12) / 5.6);
  const summary = leaf ? `${count} · ${first}` : `${node.children.length} filhos`;

  return (
    <g
      data-testid={`btree-node-${node.page_id}`}
      data-active={active}
      transform={`translate(${placed.x} ${placed.y})`}
      role="button"
      tabIndex={0}
      aria-label={`${node.node_type} página ${node.page_id}`}
      className="cursor-pointer outline-none focus-visible:opacity-80"
      onClick={() => onSelect(node.page_id)}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onSelect(node.page_id);
        }
      }}
    >
      <title>
        {leaf
          ? node.entries.map((entry) => `${entry.key}: ${entry.preview}`).join("\n")
          : `chaves: ${node.keys.join(", ")}\nfilhos: ${node.children.map((id) => `#${id}`).join(", ")}`}
      </title>
      {active && (
        <rect
          x={-4}
          y={-4}
          width={width + 8}
          height={NODE_HEIGHT + 8}
          rx={9}
          fill="none"
          strokeWidth={2}
          className={`stroke-slate-100 ${split && highlights?.splitting ? "node-pulse" : "opacity-70"}`}
        />
      )}
      <rect
        width={width}
        height={NODE_HEIGHT}
        rx={6}
        strokeWidth={highlights?.visited.has(node.page_id) || split ? 2 : 1}
        className={`fill-raised ${outline(node.page_id, highlights)}`}
      />
      {selected && <rect x={2} y={2} width={width - 4} height={NODE_HEIGHT - 4} rx={5} fill="none" className="stroke-cyan-300" />}
      <text x={6} y={13} fontSize={9} className={leaf ? "fill-cyan-300" : "fill-indigo-300"}>
        {node.node_type}
      </text>
      <text x={width - 6} y={13} fontSize={10} textAnchor="end" className="fill-slate-400">
        #{node.page_id}
      </text>
      {cells.map((cell, index) => {
        // A chave promovida vai para o pai; em splits de folha, uma cópia fica na folha nova.
        const promoted =
          (!leaf || split) && cell.key !== null && highlights?.promoted.has(String(cell.key));
        return (
          <g key={index} data-promoted={promoted || undefined}
            className={promoted && highlights?.splitting ? "node-pulse" : undefined}>
            <rect
              x={cell.x}
              y={KEY_ROW_Y}
              width={cell.width}
              height={KEY_ROW_HEIGHT}
              className={promoted ? "fill-amber-950 stroke-amber-400" : "fill-panel stroke-line"}
            />
            <text
              x={cell.x + cell.width / 2}
              y={KEY_ROW_Y + 17}
              fontSize={12}
              textAnchor="middle"
              className={promoted ? "fill-amber-200" : "fill-slate-100"}
            >
              {cell.label}
            </text>
          </g>
        );
      })}
      <text x={width / 2} y={NODE_HEIGHT - 6} fontSize={9} textAnchor="middle" className="fill-slate-500">
        {summary.length > room ? `${summary.slice(0, room - 1)}…` : summary}
      </text>
    </g>
  );
}
