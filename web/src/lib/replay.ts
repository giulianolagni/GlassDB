import type { DbStateSnapshot, TraceEvent } from "../types/glassdb";

/** Um comando executado, com o estado real antes e depois dele. */
export interface StatementTrace {
  sql: string;
  events: TraceEvent[];
  before: DbStateSnapshot;
  after: DbStateSnapshot;
}

export interface TimelineStep {
  event: TraceEvent;
  statement: number;
  /** Posição do evento dentro do seu comando. */
  local: number;
}

export function toTimeline(traces: StatementTrace[]): TimelineStep[] {
  return traces.flatMap((trace, statement) =>
    trace.events.map((event, local) => ({ event, statement, local })),
  );
}

/**
 * Passo a partir do qual a árvore "depois" é desenhada: o primeiro split (a
 * página nova só existe nela) ou o passo seguinte ao último merge (a página
 * removida só existe na anterior).
 */
function switchPoint(events: TraceEvent[]): number {
  const lastMerge = events.map((e) => e.type).lastIndexOf("NodeMerge");
  if (lastMerge >= 0) return Math.min(lastMerge + 1, events.length - 1);
  const split = events.findIndex((e) => e.type === "NodeSplit");
  if (split >= 0) return split;
  const install = events.findIndex((e) => e.type === "PageWrite" && e.target === "ram");
  return install >= 0 ? install : events.length - 1;
}

export interface Highlights {
  visited: Set<number>;
  split: Set<number>;
  merged: Set<number>;
  promoted: Set<string>;
  /** O passo atual é o próprio split. */
  splitting: boolean;
  /** Páginas do evento do passo atual. */
  active: Set<number>;
}

export function eventPages(event: TraceEvent): number[] {
  switch (event.type) {
    case "NodeSplit":
      return [event.page_id, event.new_page_id];
    case "NodeMerge":
      return [event.left_page_id, event.right_page_id];
    default:
      return "page_id" in event ? [event.page_id] : [];
  }
}

/** Destaques acumulados no comando atual até o passo `local`. */
export function highlightsAt(trace: StatementTrace, local: number): Highlights {
  const result: Highlights = {
    visited: new Set(),
    split: new Set(),
    merged: new Set(),
    promoted: new Set(),
    active: new Set(),
    splitting: trace.events[local]?.type === "NodeSplit",
  };
  for (const event of trace.events.slice(0, local + 1)) {
    if (event.type === "NodeVisit") result.visited.add(event.page_id);
    if (event.type === "NodeSplit") {
      eventPages(event).forEach((id) => result.split.add(id));
      result.promoted.add(String(event.promoted_key));
    }
    if (event.type === "NodeMerge") eventPages(event).forEach((id) => result.merged.add(id));
  }
  const current = trace.events[local];
  // Registros de controle do WAL usam `page_id` 0, que não é um nó.
  if (current) eventPages(current).forEach((id) => id !== 0 && result.active.add(id));
  return result;
}

export function treeAt(trace: StatementTrace, local: number): DbStateSnapshot {
  return local >= switchPoint(trace.events) ? trace.after : trace.before;
}
