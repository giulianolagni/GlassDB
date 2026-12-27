import { useEffect, useState } from "react";
import type { StatementTrace, TimelineStep } from "../lib/replay";
import { explainEvent } from "../lib/traceExplain";

interface Props {
  runId: number;
  traces: StatementTrace[];
  timeline: TimelineStep[];
  step: number;
  onStep: (step: number) => void;
  /** Explica por que não há eventos, quando um comando falhou. */
  note: string | null;
}

const SPEEDS = [0.5, 1, 2, 4];
const BASE_DELAY_MS = 900;

export function TimeTravelBar({ runId, traces, timeline, step, onStep, note }: Props) {
  // A reprodução pertence a uma execução: uma nova rodada começa pausada.
  const [playingRun, setPlayingRun] = useState<number | null>(null);
  const [speed, setSpeed] = useState(1);
  const last = timeline.length - 1;
  const running = playingRun === runId && step < last;

  useEffect(() => {
    if (!running) return;
    const timer = setTimeout(() => {
      onStep(step + 1);
      if (step + 1 >= last) setPlayingRun(null);
    }, BASE_DELAY_MS / speed);
    return () => clearTimeout(timer);
  }, [running, step, speed, last, onStep]);

  const current = timeline[step];
  if (!current) {
    return (
      <p className="p-4 text-sm text-slate-400" data-testid="timetravel-empty">
        {note ?? "Execute um comando SQL para percorrer os eventos do motor passo a passo."}
      </p>
    );
  }
  const info = explainEvent(current.event);
  const trace = traces[current.statement];

  const go = (next: number) => {
    setPlayingRun(null);
    onStep(Math.min(last, Math.max(0, next)));
  };
  const toggle = () => {
    if (!running && step >= last) onStep(0);
    setPlayingRun(running ? null : runId);
  };

  return (
    <div className="space-y-3 p-3" data-testid="timetravel">
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <button className="btn" aria-label="Reset do passo a passo" onClick={() => go(0)}>
          Reset
        </button>
        <button className="btn" onClick={() => go(step - 1)} disabled={step === 0}>
          Anterior
        </button>
        <button className="btn btn-accent w-20" onClick={toggle} disabled={last === 0}>
          {running ? "Pause" : "Play"}
        </button>
        <button className="btn" onClick={() => go(step + 1)} disabled={step === last}>
          Próximo
        </button>
        <label className="flex items-center gap-1 text-slate-400">
          Velocidade
          <select className="field" value={speed} onChange={(e) => setSpeed(Number(e.target.value))}>
            {SPEEDS.map((value) => (
              <option key={value} value={value}>
                {value}x
              </option>
            ))}
          </select>
        </label>
        <span className="ml-auto font-mono text-slate-300" data-testid="timetravel-position">
          Passo {step + 1} / {timeline.length}
        </span>
      </div>

      <div>
        <input
          type="range"
          className="w-full accent-amber-500"
          aria-label="Posição na linha do tempo"
          min={0}
          max={last}
          value={step}
          onChange={(e) => go(Number(e.target.value))}
        />
        <div className="flex h-2 gap-px" aria-hidden="true">
          {timeline.map((item, index) => (
            <button
              key={index}
              tabIndex={-1}
              data-event={item.event.type}
              onClick={() => go(index)}
              className={`min-w-0 flex-1 ${explainEvent(item.event).mark} ${index <= step ? "" : "opacity-25"}`}
            />
          ))}
        </div>
      </div>

      <div className="rounded-md border border-line bg-raised p-3" data-testid="timetravel-card">
        <div className="flex flex-wrap items-center gap-2 font-mono text-xs">
          <span className={`rounded border px-1.5 py-0.5 ${info.tone}`}>{info.label}</span>
          <span className="text-slate-400">{current.event.type}</span>
          <span className="ml-auto min-w-0 truncate text-slate-500" title={trace?.sql}>
            Comando {current.statement + 1}/{traces.length}: {trace?.sql}
          </span>
        </div>
        <p className="mt-2 text-sm text-slate-200">{info.text}</p>
        <p className="mt-2 font-mono text-xs break-all text-slate-500">
          {Object.entries(current.event)
            .filter(([name]) => name !== "type" && name !== "sql")
            .map(([name, value]) => `${name}=${Array.isArray(value) ? `[${value.join(",")}]` : value}`)
            .join("  ")}
        </p>
      </div>
      {note && <p className="text-xs text-amber-300">{note}</p>}
      <p className="text-xs text-slate-500">
        Em autocommit, o motor apresenta os eventos da árvore depois do WalSync: a mudança só vale
        quando está durável no log.
      </p>
    </div>
  );
}
