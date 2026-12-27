import type { BufferPoolSnapshot, TraceEvent } from "../types/glassdb";

interface Props {
  pool: BufferPoolSnapshot;
  /** Evento do passo atual do time-travel. */
  event: TraceEvent | null;
  /** O snapshot exibido não é o estado atual do motor. */
  historical: boolean;
  onSelectPage: (pageId: number) => void;
}

function notice(event: TraceEvent | null) {
  switch (event?.type) {
    case "BufferHit":
      return {
        page: event.page_id,
        tone: "border-emerald-500/40 text-emerald-300",
        ring: "ring-2 ring-emerald-400",
        text: `Acerto: a página #${event.page_id} já estava na RAM.`,
      };
    case "BufferMiss":
      return {
        page: event.page_id,
        tone: "border-cyan-500/40 text-cyan-300",
        ring: "ring-2 ring-cyan-400",
        text: `Falta: a página #${event.page_id} não estava no pool.`,
      };
    case "BufferEvict":
      return {
        page: event.page_id,
        tone: "border-amber-500/40 text-amber-300",
        ring: "ring-2 ring-amber-400",
        text: `Despejo: a página #${event.page_id} saiu do pool (${event.dirty ? "estava DIRTY" : "estava CLEAN"}).`,
      };
    default:
      return null;
  }
}

export function BufferPoolPanel({ pool, event, historical, onSelectPage }: Props) {
  const { capacity, frames, hits, misses, evictions } = pool;
  const lookups = hits + misses;
  const rate = lookups === 0 ? "—" : `${((hits / lookups) * 100).toFixed(1)}%`;
  const active = notice(event);
  const metrics: [string, number | string][] = [
    ["hits", hits],
    ["misses", misses],
    ["evictions", evictions],
    ["hit rate", rate],
  ];

  return (
    <section className="panel min-w-0 self-start" aria-label="Buffer Pool" data-testid="buffer-pool-panel">
      <h2 className="panel-title flex justify-between gap-2">
        <span>Buffer Pool LRU</span>
        <span className="font-mono normal-case">
          {frames.length}/{capacity} frames
        </span>
      </h2>
      <div className="space-y-2 p-3">
        <dl className="grid grid-cols-4 gap-2">
          {metrics.map(([name, value]) => (
            <div key={name}>
              <dt className="text-[11px] text-slate-500">{name}</dt>
              <dd className="font-mono text-sm" data-testid={`pool-${name.replace(" ", "-")}`}>
                {value}
              </dd>
            </div>
          ))}
        </dl>
        {historical && (
          <p className="text-xs text-slate-500">Snapshot do time-travel, não o estado atual.</p>
        )}
        {active && (
          <div role="status" className={`rounded border px-2 py-1 text-xs ${active.tone}`}>
            <p>{active.text}</p>
            <p className="text-slate-500">
              Os frames mostram o estado antes ou depois do comando, não o passo exato.
            </p>
          </div>
        )}
        <ol
          className="grid max-h-72 grid-cols-[repeat(auto-fill,minmax(6.5rem,1fr))] gap-2 overflow-auto p-0.5"
          aria-label="Frames, do menos ao mais recentemente usado"
        >
          {Array.from({ length: capacity }, (_, slot) => {
            const frame = frames[slot];
            if (!frame) {
              return (
                <li
                  key={`empty-${slot}`}
                  className="flex min-h-18 items-center justify-center rounded border border-dashed border-line text-[11px] text-slate-600"
                >
                  vazio
                </li>
              );
            }
            const position = [slot === 0 && "LRU", slot === frames.length - 1 && "MRU"]
              .filter(Boolean)
              .join(" · ");
            return (
              <li key={frame.page_id}>
                <button
                  type="button"
                  data-testid={`buffer-frame-${frame.page_id}`}
                  data-active={active?.page === frame.page_id}
                  title="Abrir no Hex Inspector (RAM)"
                  onClick={() => onSelectPage(frame.page_id)}
                  className={`h-full min-h-18 w-full cursor-pointer rounded border border-line bg-raised p-1.5 text-left font-mono text-[11px] hover:border-slate-500 ${active?.page === frame.page_id ? active.ring : ""}`}
                >
                  <span className="flex justify-between gap-1">
                    <span className="text-sm text-slate-100">#{frame.page_id}</span>
                    <span className="text-slate-400">{position}</span>
                  </span>
                  <span className="mt-1 flex flex-wrap items-center gap-1">
                    <span
                      className={`rounded border px-1 ${frame.dirty ? "border-amber-500/50 text-amber-300" : "border-emerald-800 text-slate-400"}`}
                    >
                      {frame.dirty ? "DIRTY" : "CLEAN"}
                    </span>
                    {frame.pin_count > 0 && <span className="text-cyan-300">pin {frame.pin_count}</span>}
                  </span>
                  {frame.lsn > 0 && <span className="mt-1 block text-slate-500">lsn {frame.lsn}</span>}
                </button>
              </li>
            );
          })}
        </ol>
        <p className="text-[11px] text-slate-500">Ordem: LRU (próximo a sair) → MRU.</p>
      </div>
    </section>
  );
}
