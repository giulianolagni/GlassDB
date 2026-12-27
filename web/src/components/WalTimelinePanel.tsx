import { useEffect, useRef } from "react";
import type { TraceEvent, WalEntrySummary, WalSnapshot } from "../types/glassdb";

interface Props {
  wal: WalSnapshot;
  /** Evento do passo atual do time-travel. */
  event: TraceEvent | null;
  /** Os painéis vizinhos exibem um snapshot antigo; o log é sempre o atual. */
  historical: boolean;
}

/** LSN do frame a que o evento se refere. */
function activeLsn(event: TraceEvent | null): number | null {
  switch (event?.type) {
    case "WalAppend":
    case "RecoveryReplay":
      return event.lsn;
    case "WalSync":
      return event.up_to_lsn;
    case "CheckpointFlush":
      return event.new_checkpoint_lsn;
    default:
      return null;
  }
}

function badge(entry: WalEntrySummary): [string, string] {
  if (!entry.crc_valid) return ["CORRUPT", "border-red-500/60 text-red-300"];
  if (entry.checkpointed) return ["CHECKPOINTED", "border-cyan-900 text-slate-400"];
  if (entry.synced) return ["SYNCED", "border-emerald-800 text-emerald-400"];
  return ["NÃO SYNC", "border-amber-600/50 text-amber-300"];
}

const crcHex = (crc: number) => `0x${crc.toString(16).padStart(8, "0").toUpperCase()}`;

export function WalTimelinePanel({ wal, event, historical }: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const lsn = activeLsn(event);
  const metrics: [string, number][] = [
    ["next_lsn", wal.next_lsn],
    ["last_synced_lsn", wal.last_synced_lsn],
    ["last_checkpoint_lsn", wal.last_checkpoint_lsn],
    ["size_bytes", wal.size_bytes],
  ];

  // Rola só o painel: `scrollIntoView` moveria a página durante o Play.
  useEffect(() => {
    const box = scroller.current;
    if (!box) return;
    const row = lsn === null ? null : box.querySelector<HTMLElement>(`[data-lsn="${lsn}"]`);
    box.scrollTo({ top: row ? row.offsetTop - box.clientHeight / 2 : box.scrollHeight });
  }, [lsn, wal]);

  return (
    <section className="panel min-w-0" aria-label="Write-Ahead Log" data-testid="wal-timeline-panel">
      <h2 className="panel-title flex justify-between gap-2">
        <span>Write-Ahead Log</span>
        <span className="font-mono normal-case">{wal.entries.length} frames no histórico</span>
      </h2>
      <div className="space-y-2 p-3">
        <dl className="flex flex-wrap gap-x-5 gap-y-1">
          {metrics.map(([name, value]) => (
            <div key={name}>
              <dt className="font-mono text-[11px] text-slate-500">{name}</dt>
              <dd className="font-mono text-sm">{value}</dd>
            </div>
          ))}
        </dl>
        {historical && (
          <p className="text-xs text-slate-500">
            Log atual do motor; o destaque indica o frame do passo.
          </p>
        )}
        {wal.corrupt_tail && (
          <p role="alert" className="rounded border border-red-500/50 px-2 py-1 text-xs text-red-300">
            Cauda corrompida: o final do log não passa na verificação de CRC32.
          </p>
        )}
        {wal.entries.length === 0 ? (
          <p className="text-xs text-slate-500">Nenhum frame no log.</p>
        ) : (
          <div ref={scroller} className="relative max-h-72 overflow-auto rounded-md border border-line">
            <table className="w-full font-mono text-[11px] whitespace-nowrap">
              <thead className="sticky top-0 bg-raised text-left text-slate-400">
                <tr>
                  {["LSN", "tx_id", "tipo", "page_id", "payload_len", "crc32", "estado"].map((name) => (
                    <th key={name} className="px-2 py-1 font-medium">
                      {name}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {wal.entries.map((entry) => {
                  const [label, tone] = badge(entry);
                  const active = entry.lsn === lsn;
                  return (
                    <tr
                      key={entry.lsn}
                      data-testid="wal-entry"
                      data-lsn={entry.lsn}
                      data-active={active}
                      className={`border-t border-line ${active ? "bg-amber-950/60 text-amber-100" : "text-slate-300"}`}
                    >
                      <td className="px-2 py-1">{entry.lsn}</td>
                      <td className="px-2 py-1">{entry.tx_id}</td>
                      <td className="px-2 py-1">{entry.record_type}</td>
                      <td className="px-2 py-1">
                        {entry.record_type === "PAGE_WRITE" ? `#${entry.page_id}` : entry.page_id}
                      </td>
                      <td className="px-2 py-1">{entry.payload_len}</td>
                      <td className="px-2 py-1">
                        {crcHex(entry.crc32)}{" "}
                        <span
                          className={entry.crc_valid ? "text-emerald-500" : "text-red-400"}
                          title={entry.crc_valid ? "CRC válido" : "CRC inválido"}
                          aria-label={entry.crc_valid ? "CRC válido" : "CRC inválido"}
                        >
                          {entry.crc_valid ? "✓" : "✗"}
                        </span>
                      </td>
                      <td className="px-2 py-1">
                        <span className={`rounded border px-1 ${tone}`}>{label}</span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </section>
  );
}
