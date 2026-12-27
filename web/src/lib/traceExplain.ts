import type { NodeType, TraceEvent, WalRecordType } from "../types/glassdb";

export type TraceLabel =
  | "Query"
  | "WAL"
  | "RAM"
  | "B+Tree"
  | "TX"
  | "Checkpoint"
  | "Crash"
  | "Recovery";

export interface TraceExplanation {
  label: TraceLabel;
  /** Classes do badge. */
  tone: string;
  /** Cor da marca na trilha do time-travel. */
  mark: string;
  text: string;
}

const STYLE: Record<TraceLabel, { tone: string; mark: string }> = {
  Query: { tone: "border-slate-500/40 text-slate-300", mark: "bg-slate-400" },
  WAL: { tone: "border-amber-500/40 text-amber-300", mark: "bg-amber-500" },
  RAM: { tone: "border-cyan-500/40 text-cyan-300", mark: "bg-cyan-500" },
  "B+Tree": { tone: "border-emerald-500/40 text-emerald-300", mark: "bg-emerald-500" },
  TX: { tone: "border-indigo-400/40 text-indigo-300", mark: "bg-indigo-400" },
  Checkpoint: { tone: "border-teal-400/40 text-teal-200", mark: "bg-teal-300" },
  Crash: { tone: "border-red-500/50 text-red-300", mark: "bg-red-500" },
  Recovery: { tone: "border-orange-400/40 text-orange-300", mark: "bg-orange-400" },
};

const RECORD: Record<WalRecordType, string> = {
  BEGIN: "início de transação",
  PAGE_WRITE: "imagem completa de uma página",
  COMMIT: "confirmação da transação",
  ROLLBACK: "abandono da transação",
  CHECKPOINT: "marco de checkpoint",
};

const node = (type: NodeType) => (type === "LEAF" ? "a folha" : "o nó interno");

/** Motivos que o motor emite em `RecoveryDiscard`. */
const REASON: Record<string, string> = {
  "rolled back": "ela sofreu ROLLBACK",
  "no COMMIT record in the log": "não há registro COMMIT no log",
};

function describe(event: TraceEvent): [TraceLabel, string] {
  switch (event.type) {
    case "QueryParsed":
      return ["Query", `O parser reconheceu um comando ${event.command}.`];
    case "WalAppend":
      return [
        "WAL",
        `Registro ${event.record_type} (${RECORD[event.record_type]}) anexado ao log com LSN ${event.lsn}, ` +
          `transação ${event.tx_id}` +
          (event.record_type === "PAGE_WRITE"
            ? `, página #${event.page_id} (${event.payload_len} bytes).`
            : "."),
      ];
    case "WalSync":
      return ["WAL", `Log tornado durável (sync) até o LSN ${event.up_to_lsn}.`];
    case "BufferHit":
      return ["RAM", `Buffer pool: a página #${event.page_id} já estava na memória (hit).`];
    case "BufferMiss":
      return ["RAM", `Buffer pool: a página #${event.page_id} não estava na memória (miss).`];
    case "BufferEvict":
      return [
        "RAM",
        `A página #${event.page_id} saiu do buffer pool para abrir espaço; ` +
          (event.dirty ? "estava modificada (dirty)." : "não tinha modificações."),
      ];
    case "PageRead":
      return [
        "RAM",
        event.source === "disk"
          ? `Página #${event.page_id} lida do disco.`
          : `Página #${event.page_id} lida da cópia privada da transação.`,
      ];
    case "PageWrite":
      return [
        "RAM",
        event.target === "disk"
          ? `Página #${event.page_id} gravada no arquivo de dados.`
          : `Página #${event.page_id} instalada no buffer pool (ainda não no disco).`,
      ];
    case "NodeVisit":
      return [
        "B+Tree",
        `Percorreu ${node(event.node_type)} #${event.page_id} ` +
          `na profundidade ${event.depth}, com chaves [${event.keys.join(", ")}] naquele momento.`,
      ];
    case "NodeSplit":
      return [
        "B+Tree",
        `Split: ${node(event.node_type)} #${event.page_id} excedeu a capacidade e passou parte do conteúdo para a nova página ` +
          `#${event.new_page_id}; a chave ${event.promoted_key} foi promovida ao pai.`,
      ];
    case "NodeMerge":
      return [
        "B+Tree",
        `Merge: o conteúdo da página #${event.right_page_id} foi fundido ${event.node_type === "LEAF" ? "na folha" : "no nó interno"} ` +
          `#${event.left_page_id}, e a página #${event.right_page_id} foi liberada.`,
      ];
    case "TxBegin":
      return ["TX", `Transação ${event.tx_id} iniciada.`];
    case "TxCommit":
      return [
        "TX",
        `Transação ${event.tx_id} confirmada, com ${event.pages_written} imagem(ns) de página no log.`,
      ];
    case "TxRollback":
      return ["TX", `Transação ${event.tx_id} desfeita (rollback).`];
    case "CheckpointStart":
      return [
        "Checkpoint",
        `Checkpoint iniciado; o anterior era o LSN ${event.last_checkpoint_lsn}.`,
      ];
    case "CheckpointFlush":
      return [
        "Checkpoint",
        `${event.pages_flushed} página(s) gravada(s) no disco e log esvaziado; ` +
          `novo checkpoint no LSN ${event.new_checkpoint_lsn}.`,
      ];
    case "CrashSimulated":
      return [
        "Crash",
        `Queda de energia: a RAM foi perdida (páginas só na memória: ` +
          `${event.lost_dirty_pages.map((id) => `#${id}`).join(", ") || "nenhuma"}). ` +
          `O log está durável até o LSN ${event.wal_last_synced_lsn}.`,
      ];
    case "RecoveryStart":
      return [
        "Recovery",
        `Recovery leu ${event.wal_frames} frame(s) do log; último checkpoint no LSN ${event.last_checkpoint_lsn}.`,
      ];
    case "RecoveryReplay":
      return [
        "Recovery",
        `Reaplicou a página #${event.page_id} da transação ${event.tx_id} (LSN ${event.lsn}).`,
      ];
    case "RecoveryDiscard":
      return [
        "Recovery",
        `Descartou a transação ${event.tx_id}: ${REASON[event.reason] ?? event.reason}.`,
      ];
    default: {
      const unknown: never = event;
      throw new Error(`evento desconhecido: ${JSON.stringify(unknown)}`);
    }
  }
}

export function explainEvent(event: TraceEvent): TraceExplanation {
  const [label, text] = describe(event);
  return { label, text, ...STYLE[label] };
}
