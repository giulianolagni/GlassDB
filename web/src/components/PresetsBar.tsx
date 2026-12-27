import type { DbConfigInput } from "../types/glassdb";

export interface Preset {
  id: "split" | "evict" | "crash" | "range";
  title: string;
  description: string;
  config: Required<DbConfigInput>;
  script: string;
  /** Simula a queda de energia depois do script. */
  crash: boolean;
}

const CREATE = "CREATE TABLE usuarios (id INT PRIMARY KEY, nome TEXT);";

function script(rows: number, ...after: string[]): string {
  const inserts = Array.from(
    { length: rows },
    (_, i) => `INSERT INTO usuarios VALUES (${i + 1}, 'item ${i + 1}');`,
  );
  return [CREATE, ...inserts, ...after].join("\n");
}

/** As quantidades de linhas dependem de `max_keys = 3`. */
const PRESETS: Preset[] = [
  {
    id: "split",
    title: "Disparar Split em Cascata na B+Tree",
    description: "O 10º INSERT divide uma folha e também o nó interno: profundidade 3.",
    config: { max_keys_per_node: 3, buffer_pool_capacity: 8 },
    script: script(10),
    crash: false,
  },
  {
    id: "evict",
    title: "Estourar Buffer Pool (LRU Eviction)",
    description: "Mais páginas que os 4 frames do pool: o LRU precisa despejar.",
    config: { max_keys_per_node: 3, buffer_pool_capacity: 4 },
    script: script(14, "SELECT * FROM usuarios;"),
    crash: false,
  },
  {
    id: "crash",
    title: "Queda de Energia + Crash Recovery via WAL",
    description: "Linhas commitadas sem CHECKPOINT e tomada puxada: só o WAL as guarda.",
    config: { max_keys_per_node: 3, buffer_pool_capacity: 6 },
    script: script(5),
    crash: true,
  },
  {
    id: "range",
    title: "Range Scan nas Folhas Encadeadas",
    description: "Desce uma vez até a folha inicial e segue next_leaf_page_id.",
    config: { max_keys_per_node: 3, buffer_pool_capacity: 8 },
    script: script(12, "SELECT * FROM usuarios WHERE id >= 3 AND id <= 10;"),
    crash: false,
  },
];

export function PresetsBar({ onRun }: { onRun: (preset: Preset) => void }) {
  return (
    <nav className="panel mb-3 p-3" aria-label="Cenários guiados">
      <p className="mb-2 text-xs text-slate-500">
        Cenários guiados · cada um apaga o banco, aplica a configuração e executa SQL real.
      </p>
      <div className="grid gap-2 sm:grid-cols-2 xl:grid-cols-4">
        {PRESETS.map((preset, index) => (
          <button
            key={preset.id}
            type="button"
            data-testid={`preset-${preset.id}`}
            className="btn text-left"
            onClick={() => onRun(preset)}
          >
            <span className="block text-sm">
              {index + 1}. {preset.title}
            </span>
            <span className="mt-0.5 block text-[11px] text-slate-500">{preset.description}</span>
          </button>
        ))}
      </div>
    </nav>
  );
}
