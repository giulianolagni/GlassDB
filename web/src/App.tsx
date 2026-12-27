import { useCallback, useEffect, useMemo, useState } from "react";
import { BTreeVisualizer } from "./components/BTreeVisualizer";
import { BufferPoolPanel } from "./components/BufferPoolPanel";
import { DiskPageMap } from "./components/DiskPageMap";
import { HexInspectorModal } from "./components/HexInspectorModal";
import { SqlConsole, type HistoryEntry, type StatementOutcome } from "./components/SqlConsole";
import { TimeTravelBar } from "./components/TimeTravelBar";
import { highlightsAt, toTimeline, treeAt, type StatementTrace } from "./lib/replay";
import { locateError, splitSql } from "./lib/splitSql";
import { errorText, glassDb } from "./lib/wasmClient";
import type { DbStateSnapshot, PageSource } from "./types/glassdb";

type Engine =
  | { kind: "loading" }
  | { kind: "ready"; version: string }
  | { kind: "error"; message: string };

/** Uma rodada do console: tudo o que o time-travel percorre. */
interface Run {
  id: number;
  traces: StatementTrace[];
  outcomes: StatementOutcome[];
  skipped: number;
}

const EMPTY_RUN: Run = { id: 0, traces: [], outcomes: [], skipped: 0 };
/** Limite do B+Tree (`MAX_INTERNAL_KEYS`). */
const MAX_KEYS_LIMIT = 339;
const HISTORY_LIMIT = 50;

export function App() {
  const [engine, setEngine] = useState<Engine>({ kind: "loading" });
  const [state, setState] = useState<DbStateSnapshot | null>(null);
  const [sql, setSql] = useState("");
  const [run, setRun] = useState<Run>(EMPTY_RUN);
  const [step, setStep] = useState(0);
  const [history, setHistory] = useState<HistoryEntry[]>([]);
  const [maxKeys, setMaxKeys] = useState("3");
  const [poolSize, setPoolSize] = useState("6");
  const [resetError, setResetError] = useState<string | null>(null);
  const [selectedPage, setSelectedPage] = useState<number | null>(null);
  const [inspector, setInspector] = useState<{ pageId: number; source: PageSource } | null>(null);

  useEffect(() => {
    let active = true;
    glassDb
      .createDb()
      .then(() => {
        if (!active) return;
        setState(glassDb.inspectState());
        setEngine({ kind: "ready", version: glassDb.getVersion() });
      })
      .catch((error: unknown) => {
        if (active) setEngine({ kind: "error", message: errorText(error) });
      });
    return () => {
      active = false;
    };
  }, []);

  const execute = useCallback(
    (source: string) => {
      if (!state) return;
      const statements = splitSql(source);
      if (statements.length === 0) return;

      const traces: StatementTrace[] = [];
      const outcomes: StatementOutcome[] = [];
      let latest = state;
      let ok = true;
      const started = performance.now();
      for (const statement of statements) {
        const text = statement.sql.trim();
        try {
          const response = glassDb.execute(statement.sql);
          traces.push({ sql: text, events: response.events, before: latest, after: response.state });
          const parsed = response.events.find((event) => event.type === "QueryParsed");
          outcomes.push({ ...response, sql: text, command: parsed?.command ?? "", error: null });
          latest = response.state;
        } catch (error) {
          ok = false;
          const message = locateError(errorText(error), statement);
          outcomes.push({
            sql: text,
            command: "",
            columns: [],
            rows: [],
            rows_affected: 0,
            message: "",
            error: message,
          });
          // Uma falha também pode ter escrito no log.
          try {
            latest = glassDb.inspectState();
          } catch {
            // O erro original, já registrado, é o que importa.
          }
          break;
        }
      }
      const ms = performance.now() - started;
      const events = traces.reduce((sum, trace) => sum + trace.events.length, 0);

      setState(latest);
      setRun((previous) => ({
        id: previous.id + 1,
        traces,
        outcomes,
        skipped: statements.length - outcomes.length,
      }));
      // Começa no resultado final; Play ou Reset voltam ao início.
      setStep(Math.max(0, events - 1));
      setHistory((previous) =>
        [{ id: (previous[0]?.id ?? 0) + 1, sql: source, ok, ms, events }, ...previous].slice(
          0,
          HISTORY_LIMIT,
        ),
      );
    },
    [state],
  );

  const keys = Number(maxKeys);
  const pool = Number(poolSize);
  const keysValid = Number.isInteger(keys) && keys >= 2 && keys <= MAX_KEYS_LIMIT;
  const poolValid = Number.isInteger(pool) && pool >= 1 && pool <= 1024;

  const reset = () => {
    try {
      const response = glassDb.reset({ max_keys_per_node: keys, buffer_pool_capacity: pool });
      setState(response.state);
      setRun((previous) => ({ ...EMPTY_RUN, id: previous.id + 1 }));
      setStep(0);
      setSelectedPage(null);
      setInspector((open) =>
        open && response.state.disk.pages.some((page) => page.page_id === open.pageId) ? open : null,
      );
      setResetError(null);
    } catch (error) {
      setResetError(errorText(error));
    }
  };

  const inspect = useCallback((pageId: number, source: PageSource) => {
    setSelectedPage(pageId);
    setInspector({ pageId, source });
  }, []);
  const closeInspector = useCallback(() => setInspector(null), []);

  const timeline = useMemo(() => toTimeline(run.traces), [run.traces]);
  const current = timeline[step];
  const trace = current ? run.traces[current.statement] : undefined;
  const shown = trace && current ? treeAt(trace, current.local) : state;
  const highlights = useMemo(
    () => (trace && current ? highlightsAt(trace, current.local) : null),
    [trace, current],
  );

  if (engine.kind !== "ready" || !state || !shown) {
    return (
      <main className="flex min-h-screen items-center justify-center p-6">
        {engine.kind === "error" ? (
          <div role="alert" className="max-w-md rounded-lg border border-red-500/40 bg-panel p-5">
            <h1 className="font-semibold text-red-300">Não foi possível carregar o motor WASM</h1>
            <p className="mt-2 font-mono text-xs break-words text-slate-400">{engine.message}</p>
            <button className="btn mt-4" onClick={() => location.reload()}>
              Recarregar
            </button>
          </div>
        ) : (
          <p role="status" className="font-mono text-sm text-slate-400">
            Carregando WASM…
          </p>
        )}
      </main>
    );
  }

  const status = state.crashed
    ? { text: "CRASHED", tone: "border-red-500/50 text-red-300" }
    : state.active_tx_id !== null
      ? { text: "TX ATIVA", tone: "border-amber-500/50 text-amber-300" }
      : { text: "ONLINE", tone: "border-emerald-500/50 text-emerald-300" };

  const historical = shown !== state;
  // Um nó fora da RAM abre no disco: a cópia em RAM seria só zeros.
  const inspectNode = (pageId: number) => {
    const inRam = state.disk.pages.some((page) => page.page_id === pageId && page.in_ram);
    inspect(pageId, inRam ? "ram" : "disk");
  };

  // Uma falta só aparece nos frames "depois" do comando, e um despejo só nos de
  // "antes": o painel usa o snapshot real que contém o frame do passo.
  const event = current?.event ?? null;
  let poolView = shown.buffer_pool;
  if (
    trace &&
    (event?.type === "BufferHit" || event?.type === "BufferMiss" || event?.type === "BufferEvict")
  ) {
    const pageId = event.page_id;
    poolView =
      [shown, trace.before, trace.after].find((snapshot) =>
        snapshot.buffer_pool.frames.some((frame) => frame.page_id === pageId),
      )?.buffer_pool ?? poolView;
  }

  const maxKey =
    state.tree.nodes.filter((node) => node.node_type === "LEAF").at(-1)?.keys.at(-1) ?? null;
  const metrics: [string, number][] = [
    ["profundidade", state.tree.depth],
    ["nós", state.tree.node_count],
    ["páginas alocadas", state.header.page_count],
    ["hits", state.buffer_pool.hits],
    ["misses", state.buffer_pool.misses],
    ["último LSN", state.wal.next_lsn - 1],
  ];

  return (
    <div className="mx-auto max-w-[110rem] p-3">
      <header className="panel mb-3 flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
        <h1 className="text-base font-semibold tracking-tight">GlassDB X-Ray</h1>
        <span className="font-mono text-xs text-slate-500" data-testid="engine-version">
          v{engine.version}
        </span>
        <span role="status" className={`rounded border px-2 py-0.5 font-mono text-xs ${status.tone}`}>
          {status.text}
        </span>
        <form
          className="ml-auto flex flex-wrap items-center gap-2 text-xs text-slate-400"
          onSubmit={(e) => {
            e.preventDefault();
            if (keysValid && poolValid) reset();
          }}
          noValidate
        >
          <label className="flex items-center gap-1">
            max_keys
            <input
              type="number"
              className="field w-20 font-mono"
              min={2}
              max={MAX_KEYS_LIMIT}
              value={maxKeys}
              aria-invalid={!keysValid}
              onChange={(e) => setMaxKeys(e.target.value)}
            />
          </label>
          <label className="flex items-center gap-1">
            pool_size
            <input
              type="number"
              className="field w-20 font-mono"
              min={1}
              max={1024}
              value={poolSize}
              aria-invalid={!poolValid}
              onChange={(e) => setPoolSize(e.target.value)}
            />
          </label>
          <button
            className="btn"
            aria-label="Reset do banco de dados"
            title="Apaga o banco e aplica a configuração"
            disabled={!keysValid || !poolValid}
          >
            Reset
          </button>
        </form>
        {(!keysValid || !poolValid || resetError) && (
          <p role="alert" className="w-full text-right text-xs text-red-300">
            {resetError ?? `max_keys: inteiro de 2 a ${MAX_KEYS_LIMIT}; pool_size: inteiro de 1 a 1024.`}
          </p>
        )}
      </header>

      <main className="grid gap-3 lg:grid-cols-[minmax(0,1fr)_28rem]">
        <div className="min-w-0 space-y-3">
          <dl className="panel grid grid-cols-3 gap-2 px-4 py-2 sm:grid-cols-6">
            {metrics.map(([name, value]) => (
              <div key={name}>
                <dt className="text-[11px] text-slate-500">{name}</dt>
                <dd className="font-mono text-sm">{value}</dd>
              </div>
            ))}
          </dl>
          <section className="panel" aria-label="B+Tree">
            <h2 className="panel-title">B+Tree viva</h2>
            {shown.crashed && (
              <p className="px-3 pt-2 text-xs text-amber-300">
                Banco em crash: esta é a árvore gravada no disco, possivelmente desatualizada.
              </p>
            )}
            <BTreeVisualizer
              tree={shown.tree}
              highlights={highlights}
              selectedPage={selectedPage}
              emptyText={
                current && state.tree.nodes.length > 0
                  ? "Neste passo a árvore ainda está vazia."
                  : "Árvore vazia — execute CREATE TABLE e INSERT ou clique em um atalho SQL"
              }
              onSelectPage={inspectNode}
            />
            {selectedPage !== null && (
              <p className="border-t border-line px-3 py-1.5 font-mono text-xs text-slate-400">
                Página #{selectedPage} selecionada
              </p>
            )}
          </section>
          <section className="panel" aria-label="Time-Travel">
            <h2 className="panel-title">Time-Travel</h2>
            <TimeTravelBar
              runId={run.id}
              traces={run.traces}
              timeline={timeline}
              step={step}
              onStep={setStep}
              note={
                run.outcomes.some((outcome) => outcome.error !== null)
                  ? "O comando que falhou não entra na linha do tempo: o WASM não devolve eventos de erros."
                  : null
              }
            />
          </section>
          <div className="grid gap-3 xl:grid-cols-2">
            <BufferPoolPanel
              pool={poolView}
              event={event}
              historical={poolView !== state.buffer_pool}
              onSelectPage={(pageId) => inspect(pageId, "ram")}
            />
            <DiskPageMap
              disk={shown.disk}
              historical={historical}
              onSelectPage={(pageId) => inspect(pageId, "disk")}
            />
          </div>
        </div>

        <section className="panel min-w-0 self-start" aria-label="Console SQL">
          <h2 className="panel-title">Console SQL</h2>
          <SqlConsole
            sql={sql}
            onChange={setSql}
            onRun={execute}
            disabled={state.crashed}
            outcomes={run.outcomes}
            skipped={run.skipped}
            history={history}
            schema={state.schema}
            maxKey={maxKey}
          />
        </section>
      </main>
      {inspector && (
        <HexInspectorModal
          pageId={inspector.pageId}
          source={inspector.source}
          state={state}
          historical={historical}
          onChange={inspect}
          onClose={closeInspector}
        />
      )}
    </div>
  );
}
