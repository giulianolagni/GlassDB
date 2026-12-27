import { memo, useEffect, useMemo, useRef, useState } from "react";
import { PAGE_TYPES } from "../lib/pageTypes";
import { errorText, glassDb } from "../lib/wasmClient";
import type {
  ByteRegion,
  DbStateSnapshot,
  PageHexInspection,
  PageSource,
  PageType,
} from "../types/glassdb";

interface Props {
  pageId: number;
  source: PageSource;
  /** Estado atual do motor: os bytes lidos são sempre os de agora. */
  state: DbStateSnapshot;
  /** O time-travel está exibindo um snapshot antigo atrás do modal. */
  historical: boolean;
  onChange: (pageId: number, source: PageSource) => void;
  onClose: () => void;
}

type Kind = ByteRegion["kind"];

const ROW = 16;
const SOURCES: [PageSource, string][] = [
  ["ram", "RAM"],
  ["disk", "Disco"],
];

const hex = (value: number, width: number) => value.toString(16).toUpperCase().padStart(width, "0");

/** Textos em PT-BR; os limites de cada região vêm sempre do motor. */
function describe(kind: Kind, page: PageType): [string, string] {
  switch (kind) {
    case "Header":
      if (page === "HEADER") {
        return [
          "Cabeçalho do banco",
          "magic, versão, tamanho da página, raiz, total de páginas, freelist, max keys, LSN de checkpoint",
        ];
      }
      if (page === "FREE") return ["Cabeçalho de página livre", "tipo da página e próxima página livre"];
      return ["Cabeçalho do nó", "tipo, flags, nº de chaves, pai, próxima folha, offset do espaço livre"];
    case "Catalog":
      return ["Catálogo", "schema da tabela: magic, versão, tamanho, colunas"];
    case "KeysCells":
      return page === "LEAF"
        ? ["Células", "chave (i64), tamanho do valor (u32), valor"]
        : ["Chaves e filhos", "filho (u32), depois pares de chave (i64) e filho"];
    case "FreeSpace":
      return page === "HEADER"
        ? ["Reservado", "espaço não usado da página 0"]
        : ["Espaço livre", "zeros"];
    case "Unallocated":
      return ["Não alocada", "sem conteúdo nesta fonte"];
  }
}

type Fetched = { page: PageHexInspection; error: null } | { page: null; error: string };

function fetchPage(pageId: number, source: PageSource): Fetched {
  try {
    return { page: glassDb.getPageHex(pageId, source), error: null };
  } catch (error) {
    return { page: null, error: errorText(error) };
  }
}

/** Memorizada: destacar uma região não redesenha os 4096 bytes. */
const HexRows = memo(function HexRows({
  page,
  other,
  rows,
}: {
  page: PageHexInspection;
  other: number[] | null;
  rows: number;
}) {
  const kinds: Kind[] = [];
  for (const region of page.regions) {
    for (let at = region.start; at < region.end; at += 1) kinds[at] = region.kind;
  }

  return Array.from({ length: rows }, (_, row) => {
    const offset = row * ROW;
    const bytes = page.bytes.slice(offset, offset + ROW);
    return (
      <div key={row} data-row={row} className="hex-row flex gap-3 whitespace-pre">
        <span className="text-slate-500">0x{hex(offset, 4)}</span>
        <span className="flex">
          {bytes.map((byte, index) => (
            <span
              key={index}
              className={`hex-byte ${index === 8 ? "ml-2" : ""}`}
              data-kind={kinds[offset + index]}
              data-diff={other && other[offset + index] !== byte ? true : undefined}
            >
              {hex(byte, 2)}
            </span>
          ))}
        </span>
        <span className="text-slate-400">
          {bytes.map((b) => (b >= 0x20 && b <= 0x7e ? String.fromCharCode(b) : ".")).join("")}
        </span>
      </div>
    );
  });
});

export function HexInspectorModal({ pageId, source, state, historical, onChange, onClose }: Props) {
  const [compare, setCompare] = useState(false);
  const [hideZeros, setHideZeros] = useState(false);
  const [hovered, setHovered] = useState<Kind | null>(null);
  const [pinned, setPinned] = useState<Kind | null>(null);
  const [jump, setJump] = useState<{ row: number } | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);

  const live = state.disk.pages.find((entry) => entry.page_id === pageId);
  const inRam = live?.in_ram ?? false;
  const missingInRam = source === "ram" && !inRam;
  const comparing = compare && inRam;

  // `state` muda a cada comando e força uma nova leitura dos bytes.
  const current = useMemo(() => fetchPage(pageId, source), [pageId, source, state]);
  const counterpart = useMemo(
    () => (comparing ? fetchPage(pageId, source === "ram" ? "disk" : "ram") : null),
    [comparing, pageId, source, state],
  );
  const page = current.page;
  const other = counterpart?.page?.bytes ?? null;

  const differences = useMemo(
    () => (page && other ? page.bytes.flatMap((byte, i) => (byte === other[i] ? [] : [i])) : []),
    [page, other],
  );
  const usedRows = useMemo(() => {
    if (!page) return 0;
    let lastByte = page.bytes.length - 1;
    while (lastByte >= 0 && page.bytes[lastByte] === 0) lastByte -= 1;
    const last = Math.max(lastByte, differences.at(-1) ?? -1);
    return Math.max(1, Math.ceil((last + 1) / ROW));
  }, [page, differences]);
  const totalRows = page ? Math.ceil(page.bytes.length / ROW) : 0;
  const rows = hideZeros ? usedRows : totalRows;

  useEffect(() => {
    const previous = document.activeElement;
    const overflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    closeButton.current?.focus();
    return () => {
      document.body.style.overflow = overflow;
      if (previous instanceof HTMLElement || previous instanceof SVGElement) previous.focus();
    };
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    scroller.current?.scrollTo({ top: 0 });
    setPinned(null);
    setHovered(null);
    setJump(null);
  }, [pageId]);

  useEffect(() => {
    const box = scroller.current;
    const row = jump && box?.querySelector<HTMLElement>(`[data-row="${jump.row}"]`);
    if (box && row) box.scrollTo({ top: row.offsetTop, behavior: "smooth" });
  }, [jump]);

  const goTo = (region: ByteRegion) => {
    const row = Math.floor(region.start / ROW);
    if (row >= rows) setHideZeros(false);
    setPinned(region.kind);
    setJump({ row });
  };

  const lastPage = state.disk.pages.length - 1;
  const badge = "rounded border px-1.5 py-0.5";

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-2 sm:p-4"
      onMouseDown={(event) => event.target === event.currentTarget && onClose()}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="hex-title"
        data-testid="hex-inspector-modal"
        className="panel flex h-full max-h-[56rem] w-full max-w-6xl flex-col overflow-hidden shadow-2xl"
      >
        <header className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2 text-xs">
          <h2 id="hex-title" className="text-sm font-semibold">
            Hex Inspector
          </h2>
          <button
            className="btn"
            aria-label="Página anterior"
            disabled={pageId <= 0}
            onClick={() => onChange(pageId - 1, source)}
          >
            &lt;
          </button>
          <span className="font-mono text-sm" data-testid="hex-page-id">
            #{pageId}
          </span>
          <button
            className="btn"
            aria-label="Próxima página"
            disabled={pageId >= lastPage}
            onClick={() => onChange(pageId + 1, source)}
          >
            &gt;
          </button>
          <div className="flex" role="group" aria-label="Origem dos bytes">
            {SOURCES.map(([value, label]) => (
              <button
                key={value}
                data-testid={`hex-source-${value}`}
                aria-pressed={source === value}
                className={`btn ${source === value ? "btn-accent" : ""}`}
                onClick={() => onChange(pageId, value)}
              >
                {label}
              </button>
            ))}
          </div>
          {page && (
            <div className="flex flex-wrap gap-1 font-mono">
              <span className={`${badge} border-line text-slate-400`}>{page.size} bytes</span>
              <span className={`${badge} ${PAGE_TYPES[page.page_type].tone}`}>{page.page_type}</span>
              {page.out_of_sync && (
                <span className={`${badge} border-amber-500/50 text-amber-300`}>RAM ≠ Disco</span>
              )}
            </div>
          )}
          <button ref={closeButton} className="btn ml-auto" data-testid="hex-close" onClick={onClose}>
            Fechar
          </button>
        </header>

        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 border-b border-line px-3 py-1.5 text-xs text-slate-400">
          <label className={`flex items-center gap-1 ${inRam ? "" : "opacity-40"}`}>
            <input
              type="checkbox"
              data-testid="hex-compare"
              checked={comparing}
              disabled={!inRam}
              onChange={(event) => setCompare(event.target.checked)}
            />
            Comparar RAM × Disco
          </label>
          <label className="flex items-center gap-1">
            <input
              type="checkbox"
              checked={hideZeros}
              onChange={(event) => setHideZeros(event.target.checked)}
            />
            Ocultar linhas só de zeros finais
          </label>
          {counterpart?.page && (
            <span className="font-mono text-amber-300" data-testid="hex-diff-count">
              {differences.length} bytes diferentes
            </span>
          )}
          {counterpart?.error && <span className="text-red-300">{counterpart.error}</span>}
          {historical && <span>Bytes do estado atual do motor, não do passo do time-travel.</span>}
          {missingInRam && (
            <span role="status" className="text-amber-300">
              Esta página não está na RAM; não há o que comparar.{" "}
              <button className="cursor-pointer underline" onClick={() => onChange(pageId, "disk")}>
                Ver no disco
              </button>
            </span>
          )}
          {inRam && live?.disk_page_type === "UNALLOCATED" && (
            <span role="status" className="text-amber-300">
              Ainda não gravada no disco.
              {source === "disk" && (
                <>
                  {" "}
                  <button className="cursor-pointer underline" onClick={() => onChange(pageId, "ram")}>
                    Ver na RAM
                  </button>
                </>
              )}
            </span>
          )}
        </div>

        {current.error !== null && (
          <p role="alert" className="p-4 text-sm text-red-300">
            {current.error}
          </p>
        )}
        {page && (
          <div className="flex min-h-0 flex-1 flex-col md:flex-row">
            <ul
              className="max-h-40 shrink-0 space-y-1 overflow-auto border-b border-line p-2 md:max-h-none md:w-72 md:border-r md:border-b-0"
              aria-label="Regiões da página"
            >
              {page.regions.map((region) => {
                const [name, description] = describe(region.kind, page.page_type);
                return (
                  <li key={region.kind}>
                    <button
                      data-testid={`hex-region-${region.kind}`}
                      aria-pressed={pinned === region.kind}
                      className="w-full cursor-pointer rounded border border-line bg-raised p-2 text-left text-xs hover:border-slate-500 aria-pressed:border-slate-300"
                      onClick={() => goTo(region)}
                      onMouseEnter={() => setHovered(region.kind)}
                      onMouseLeave={() => setHovered(null)}
                      onFocus={() => setHovered(region.kind)}
                      onBlur={() => setHovered(null)}
                    >
                      <span className="flex items-center gap-1.5 text-slate-200">
                        <span className="hex-byte hex-swatch" data-kind={region.kind} />
                        {name}
                      </span>
                      <span className="mt-1 block font-mono text-[11px] text-slate-400">
                        {region.start}..{region.end} · 0x{hex(region.start, 4)}..0x{hex(region.end, 4)}
                      </span>
                      <span className="mt-1 block text-[11px] text-slate-500">{description}</span>
                    </button>
                  </li>
                );
              })}
              <li className="text-[11px] text-slate-500">Intervalos [início, fim): o fim é exclusivo.</li>
            </ul>
            <div
              ref={scroller}
              data-testid="hex-grid"
              data-highlight={hovered ?? pinned ?? undefined}
              className="relative min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-xs leading-5"
            >
              <HexRows page={page} other={other} rows={rows} />
              {rows < totalRows && (
                <p className="py-1 text-slate-500">
                  … {totalRows - rows} linhas de zeros ocultas (até 0x{hex(page.bytes.length - 1, 4)})
                </p>
              )}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
