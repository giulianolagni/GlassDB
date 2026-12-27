import { useCallback, useEffect, useMemo, useState } from "react";
import { BTreeVisualizer } from "./components/BTreeVisualizer";
import { BufferPoolPanel } from "./components/BufferPoolPanel";
import { DiskPageMap } from "./components/DiskPageMap";
import { HexInspectorModal } from "./components/HexInspectorModal";
import { PresetsBar, type Preset } from "./components/PresetsBar";
import { SqlConsole, type HistoryEntry, type StatementOutcome } from "./components/SqlConsole";
import { TimeTravelBar } from "./components/TimeTravelBar";
import { WalTimelinePanel } from "./components/WalTimelinePanel";
import { highlightsAt, toTimeline, treeAt, type StatementTrace } from "./lib/replay";
import { locateError, splitSql } from "./lib/splitSql";
import { errorText, glassDb } from "./lib/wasmClient";
import type { DbStateSnapshot, PageSource, RecoveryReport, TraceEvent } from "./types/glassdb";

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

/** Executa os comandos em sequência, a partir de `before`; para no primeiro erro. */
function runScript(source: string, before: DbStateSnapshot) {
  const statements = splitSql(source);
  const traces: StatementTrace[] = [];
  const outcomes: StatementOutcome[] = [];
  let latest = before;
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
  const skipped = statements.length - outcomes.length;
  return { traces, outcomes, skipped, latest, ok, ms };
}

const countEvents = (traces: StatementTrace[]) =>
  traces.reduce((sum, trace) => sum + trace.events.length, 0);

const pageList = (ids: number[]) => ids.map((id) => `#${id}`).join(", ") || "nenhuma";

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
  const [actionError, setActionError] = useState<string | null>(null);
  const [report, setReport] = useState<RecoveryReport | null>(null);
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

  /** Publica uma rodada; `latest` é o snapshot que fica na tela. */
  const publish = useCallback((next: Omit<Run, "id">, latest: DbStateSnapshot) => {
    setState(latest);
    setRun((previous) => ({ ...next, id: previous.id + 1 }));
    // Começa no resultado final; Play ou Reset voltam ao início.
    setStep(Math.max(0, countEvents(next.traces) - 1));
    setActionError(null);
  }, []);

  const remember = useCallback((sql: string, ok: boolean, ms: number, events: number) => {
    setHistory((previous) =>
      [{ id: (previous[0]?.id ?? 0) + 1, sql, ok, ms, events }, ...previous].slice(0, HISTORY_LIMIT),
    );
  }, []);

  const execute = useCallback(
    (source: string) => {
      if (!state || splitSql(source).length === 0) return;
      const result = runScript(source, state);
      publish(result, result.latest);
      remember(source, result.ok, result.ms, countEvents(result.traces));
    },
    [state, publish, remember],
  );

  const keys = Number(maxKeys);
  const pool = Number(poolSize);
  const keysValid = Number.isInteger(keys) && keys >= 2 && keys <= MAX_KEYS_LIMIT;
  const poolValid = Number.isInteger(pool) && pool >= 1 && pool <= 1024;

  /** Apaga o banco e a rodada em tela. `null` se o motor recusar a configuração. */
  const resetDb = (maxKeysPerNode: number, capacity: number): DbStateSnapshot | null => {
    try {
      const response = glassDb.reset({
        max_keys_per_node: maxKeysPerNode,
        buffer_pool_capacity: capacity,
      });
      publish(EMPTY_RUN, response.state);
      setReport(null);
      setSelectedPage(null);
      setInspector((open) =>
        open && response.state.disk.pages.some((page) => page.page_id === open.pageId) ? open : null,
      );
      setResetError(null);
      return response.state;
    } catch (error) {
      setResetError(errorText(error));
      return null;
    }
  };

  /** Queda de energia real; `previous` são os comandos que a antecederam na mesma rodada. */
  const crash = (before: DbStateSnapshot, previous: Omit<Run, "id">) => {
    try {
      const response = glassDb.simulateCrash();
      const trace = {
        sql: "Queda de energia",
        events: response.events,
        before,
        after: response.state,
      };
      publish({ ...previous, traces: [...previous.traces, trace] }, response.state);
      setReport(null);
    } catch (error) {
      setActionError(errorText(error));
    }
  };

  const recover = () => {
    if (!state) return;
    try {
      const response = glassDb.recover();
      const trace = {
        sql: "Recovery via WAL",
        events: response.events,
        before: state,
        after: response.state,
      };
      publish({ ...EMPTY_RUN, traces: [trace] }, response.state);
      setReport(response.report);
    } catch (error) {
      setActionError(errorText(error));
    }
  };

  const runPreset = (preset: Preset) => {
    const { max_keys_per_node, buffer_pool_capacity } = preset.config;
    const fresh = resetDb(max_keys_per_node, buffer_pool_capacity);
    if (!fresh) return;
    setMaxKeys(String(max_keys_per_node));
    setPoolSize(String(buffer_pool_capacity));
    setInspector(null);
    setSql(preset.script);
    const result = runScript(preset.script, fresh);
    publish(result, result.latest);
    remember(preset.script, result.ok, result.ms, countEvents(result.traces));
    if (preset.crash && result.ok) crash(result.latest, result);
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
  const lostPages = run.traces
    .flatMap<TraceEvent>((entry) => entry.events)
    .find((entry) => entry.type === "CrashSimulated")?.lost_dirty_pages;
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
        <span
          role="status"
          data-testid="db-status"
          className={`rounded border px-2 py-0.5 font-mono text-xs ${status.tone}`}
        >
          {status.text}
        </span>
        <div className="flex flex-wrap gap-2 text-xs" role="group" aria-label="Durabilidade">
          <button
            type="button"
            className="btn font-mono"
            data-testid="btn-checkpoint"
            title="Grava as páginas no arquivo e esvazia o WAL"
            disabled={state.crashed || state.active_tx_id !== null}
            onClick={() => execute("CHECKPOINT;")}
          >
            CHECKPOINT
          </button>
          <button
            type="button"
            className="btn border-red-500/60 text-red-300"
            data-testid="btn-simulate-crash"
            disabled={state.crashed}
            onClick={() => crash(state, EMPTY_RUN)}
          >
            Puxar da Tomada (Simular Crash)
          </button>
          <button
            type="button"
            className={`btn ${state.crashed ? "border-emerald-500/70 text-emerald-300" : ""}`}
            data-testid="btn-recover"
            disabled={!state.crashed}
            onClick={recover}
          >
            Religar e Recuperar via WAL
          </button>
        </div>
        <form
          className="ml-auto flex flex-wrap items-center gap-2 text-xs text-slate-400"
          onSubmit={(e) => {
            e.preventDefault();
            if (keysValid && poolValid) resetDb(keys, pool);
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
        {actionError && (
          <p role="alert" className="w-full text-xs text-red-300">
            {actionError}
          </p>
        )}
      </header>

      <PresetsBar onRun={runPreset} />

      {state.crashed && (
        <div
          role="alert"
          data-testid="crash-banner"
          className="mb-3 rounded-lg border border-red-500/50 bg-red-950/30 px-4 py-3 text-sm"
        >
          <p className="font-semibold text-red-300">Queda de energia: a RAM foi apagada.</p>
          <ul className="mt-1 space-y-0.5 text-xs text-slate-300">
            <li>
              Páginas modificadas que só existiam na memória (perdidas):{" "}
              <span className="font-mono text-red-200">{pageList(lostPages ?? [])}</span>
            </li>
            <li>
              Disco congelado no estado antigo: {state.tree.node_count} nó(s) na árvore gravada,
              último checkpoint no LSN {state.disk.last_checkpoint_lsn}.
            </li>
            <li>
              WAL intacto: {state.wal.size_bytes} bytes, durável até o LSN {state.wal.last_synced_lsn}.
              Use <strong>Religar e Recuperar via WAL</strong>.
            </li>
          </ul>
        </div>
      )}

      {report && (
        <div
          role="status"
          data-testid="recovery-report"
          className="mb-3 rounded-lg border border-emerald-500/40 bg-panel px-4 py-3"
        >
          <p className="text-sm text-emerald-300">Recovery concluído</p>
          <p className="mt-1 font-mono text-xs break-words text-slate-300">
            replayed_txs: [{report.replayed_txs.join(", ")}] · replayed_pages: {report.replayed_pages} ·
            discarded_txs: [{report.discarded_txs.join(", ")}] · truncated_bytes:{" "}
            {report.truncated_bytes}
          </p>
        </div>
      )}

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
                {state.crashed
                  ? "Banco em crash: esta é a árvore gravada no disco, possivelmente desatualizada."
                  : "Passo anterior ao fim do recovery: esta é a árvore que estava no disco antes dele."}
              </p>
            )}
            <BTreeVisualizer
              tree={shown.tree}
              highlights={highlights}
              selectedPage={selectedPage}
              emptyText={
                shown.crashed
                  ? state.crashed
                    ? "A árvore gravada no disco está vazia. O que foi confirmado está no WAL: religue para recuperar."
                    : "Neste passo o recovery ainda está reaplicando o WAL; antes dele, a árvore no disco estava vazia."
                  : current && state.tree.nodes.length > 0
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
          <WalTimelinePanel wal={state.wal} event={event} historical={historical} />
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
