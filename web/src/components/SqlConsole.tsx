import { useEffect, useRef } from "react";
import type { Int64, SqlValue, TableSchema } from "../types/glassdb";

export interface StatementOutcome {
  sql: string;
  command: string;
  rows_affected: number;
  columns: string[];
  rows: SqlValue[][];
  message: string;
  error: string | null;
}

export interface HistoryEntry {
  id: number;
  sql: string;
  ok: boolean;
  ms: number;
  events: number;
}

interface Props {
  sql: string;
  onChange: (sql: string) => void;
  onRun: (sql: string) => void;
  disabled: boolean;
  outcomes: StatementOutcome[];
  /** Comandos não executados porque um anterior falhou. */
  skipped: number;
  history: HistoryEntry[];
  schema: TableSchema | null;
  maxKey: Int64 | null;
}

const MAX_RENDERED_ROWS = 200;

function sample(schema: TableSchema, key: bigint): string {
  const values = schema.columns.map((column) => {
    if (column.is_primary_key) return String(key);
    if (column.col_type === "Int") return String(key * 10n);
    if (column.col_type === "Bool") return key % 2n === 0n ? "TRUE" : "FALSE";
    return `'item ${key}'`;
  });
  return `INSERT INTO ${schema.name} VALUES (${values.join(", ")});`;
}

function shortcuts(schema: TableSchema | null, maxKey: Int64 | null): [string, string][] {
  const create: [string, string] = [
    "CREATE TABLE",
    "CREATE TABLE usuarios (id INT PRIMARY KEY, nome TEXT);",
  ];
  if (!schema) return [create];
  const key = schema.columns.find((column) => column.is_primary_key)?.name ?? "id";
  const next = maxKey === null ? 1n : BigInt(maxKey) + 1n;
  const inserts = [0n, 1n, 2n, 3n, 4n].map((i) => sample(schema, next + i)).join("\n");
  return [
    ["INSERT", inserts],
    ["SELECT *", `SELECT * FROM ${schema.name};`],
    ["RANGE SCAN", `SELECT * FROM ${schema.name} WHERE ${key} >= 2 AND ${key} <= 8;`],
    ["DELETE", `DELETE FROM ${schema.name} WHERE ${key} = ${maxKey ?? 1};`],
  ];
}

export function SqlConsole(props: Props) {
  const { sql, onChange, onRun, disabled, outcomes, skipped, history, schema, maxKey } = props;
  const results = useRef<HTMLDivElement>(null);
  // Um SELECT no fim de um script longo ficaria escondido abaixo dos demais resultados.
  useEffect(() => {
    const box = results.current;
    if (box && outcomes.at(-1)?.columns.length) box.scrollTop = box.scrollHeight;
  }, [outcomes]);
  const run = () => {
    if (!disabled && sql.trim()) onRun(sql);
  };

  return (
    <div className="space-y-3 p-3">
      <div className="flex flex-wrap gap-1.5">
        {shortcuts(schema, maxKey).map(([label, text]) => (
          <button key={label} className="btn font-mono text-xs" title={text} onClick={() => onChange(text)}>
            {label}
          </button>
        ))}
      </div>
      <textarea
        data-testid="sql-editor"
        aria-label="Editor SQL"
        className="field h-32 w-full resize-y font-mono text-sm"
        spellCheck={false}
        placeholder="CREATE TABLE usuarios (id INT PRIMARY KEY, nome TEXT);"
        value={sql}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
            e.preventDefault();
            run();
          }
        }}
      />
      <div className="flex items-center justify-between gap-3">
        <p className="text-xs text-slate-500">
          Vários comandos separados por <code>;</code> rodam em sequência; o time-travel acumula os
          eventos da rodada. A execução para no primeiro erro.
        </p>
        <button className="btn btn-accent shrink-0" onClick={run} disabled={disabled} title="Ctrl+Enter">
          Executar
        </button>
      </div>

      {outcomes.length > 0 && (
        <div ref={results} className="max-h-96 space-y-2 overflow-auto" data-testid="sql-results">
          {outcomes.map((outcome, index) => (
            <Outcome key={index} outcome={outcome} />
          ))}
          {skipped > 0 && (
            <p className="text-xs text-amber-300">{skipped} comando(s) seguinte(s) não executado(s).</p>
          )}
        </div>
      )}

      {history.length > 0 && (
        <div>
          <h3 className="mb-1 text-xs tracking-wide text-slate-500 uppercase">Histórico</h3>
          <ul className="max-h-56 overflow-auto rounded-md border border-line" data-testid="sql-history">
            {history.map((entry) => (
              <li key={entry.id} className="flex items-center gap-2 border-b border-line px-2 py-1.5 text-xs last:border-0">
                <span className={entry.ok ? "text-emerald-400" : "text-red-400"}>
                  {entry.ok ? "ok" : "erro"}
                </span>
                <button
                  className="min-w-0 flex-1 cursor-pointer truncate text-left font-mono text-slate-300 hover:text-slate-100"
                  title={`Carregar no editor:\n${entry.sql}`}
                  onClick={() => onChange(entry.sql)}
                >
                  {entry.sql}
                </button>
                <span className="shrink-0 font-mono text-slate-500">
                  {entry.ms.toFixed(1)} ms · {entry.events} ev
                </span>
                <button className="btn" onClick={() => onRun(entry.sql)} disabled={disabled}>
                  Reexecutar
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

/** Resumo em PT-BR a partir dos dados reais da resposta. */
function summary({ command, rows, rows_affected }: StatementOutcome): string {
  switch (command) {
    case "CREATE TABLE":
      return "Tabela criada.";
    case "INSERT":
      return `${rows_affected} linha(s) inserida(s).`;
    case "DELETE":
      return `${rows_affected} linha(s) removida(s).`;
    case "SELECT":
      return `${rows.length} linha(s) selecionada(s).`;
    case "BEGIN":
      return "Transação iniciada.";
    case "COMMIT":
      return "Transação confirmada.";
    case "ROLLBACK":
      return "Transação desfeita.";
    case "CHECKPOINT":
      return "Checkpoint concluído.";
    case "EXPLAIN":
      return "Plano de execução:";
    default:
      return "Comando executado.";
  }
}

/** "Linha L, coluna C — encontrado X", extraído de um erro de sintaxe do motor. */
function syntaxLocation(error: string): string | null {
  const match = /^syntax error at line (\d+), column (\d+).*\(found (.+)\)$/s.exec(error);
  if (!match) return null;
  const [, line, column, token] = match;
  const found = token === "end of statement" ? "fim do comando" : token;
  return `Linha ${line}, coluna ${column} — encontrado ${found}`;
}

function Outcome({ outcome }: { outcome: StatementOutcome }) {
  if (outcome.error !== null) {
    const syntax = outcome.error.startsWith("syntax error");
    const location = syntaxLocation(outcome.error);
    return (
      <div role="alert" className="rounded-md border border-red-500/40 bg-red-950/30 p-2">
        <p className="text-sm text-red-300">{syntax ? "Erro de sintaxe" : "Erro de execução"}</p>
        {location && <p className="mt-1 text-sm text-red-200">{location}</p>}
        <p className="mt-1 font-mono text-xs break-words text-red-200/70">{outcome.error}</p>
      </div>
    );
  }
  return (
    <div className="rounded-md border border-line">
      <p className="px-2 pt-1 text-sm text-slate-200">{summary(outcome)}</p>
      <p className="px-2 pb-1 font-mono text-xs break-words text-slate-500">{outcome.message}</p>
      {outcome.columns.length > 0 && (
        <div className="overflow-x-auto border-t border-line">
          <table className="w-full font-mono text-xs">
            <thead className="bg-raised text-slate-400">
              <tr>
                {outcome.columns.map((column, index) => (
                  <th key={index} className="px-2 py-1 text-left font-medium">
                    {column}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {outcome.rows.slice(0, MAX_RENDERED_ROWS).map((row, index) => (
                <tr key={index} className="border-t border-line">
                  {row.map((value, column) => (
                    <td key={column} className="px-2 py-1 whitespace-pre">
                      {typeof value === "boolean" ? (value ? "TRUE" : "FALSE") : value}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
          {outcome.rows.length > MAX_RENDERED_ROWS && (
            <p className="px-2 py-1 text-xs text-slate-500">
              Mostrando {MAX_RENDERED_ROWS} de {outcome.rows.length} linhas.
            </p>
          )}
        </div>
      )}
    </div>
  );
}
