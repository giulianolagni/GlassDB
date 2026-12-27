import { PAGE_TYPES } from "../lib/pageTypes";
import type { DiskPageSnapshot, DiskSnapshot, PageType } from "../types/glassdb";

interface Props {
  disk: DiskSnapshot;
  historical: boolean;
  onSelectPage: (pageId: number) => void;
}

/** O que o motor usaria agora: a cópia em RAM, senão a do disco. */
const typeOf = (page: DiskPageSnapshot): PageType =>
  page.in_ram ? page.ram_page_type : page.disk_page_type;

export function DiskPageMap({ disk, historical, onSelectPage }: Props) {
  const stale = disk.pages.filter((page) => page.out_of_sync).length;
  const free = disk.pages.filter((page) => typeOf(page) === "FREE").length;
  const summary: [string, number | string][] = [
    ["páginas", disk.pages.length],
    ["no arquivo", disk.page_count],
    ["defasadas", stale],
    ["livres", free],
    ["checkpoint LSN", disk.last_checkpoint_lsn || "—"],
  ];

  return (
    <section className="panel min-w-0 self-start" aria-label="Mapa de disco" data-testid="disk-page-map">
      <h2 className="panel-title">Mapa de páginas · 4 KB</h2>
      <div className="space-y-2 p-3">
        <dl className="flex flex-wrap gap-x-4 gap-y-1">
          {summary.map(([name, value]) => (
            <div key={name}>
              <dt className="text-[11px] text-slate-500">{name}</dt>
              <dd className={`font-mono text-sm ${name === "defasadas" && stale > 0 ? "text-amber-300" : ""}`}>
                {value}
              </dd>
            </div>
          ))}
        </dl>
        {historical && (
          <p className="text-xs text-slate-500">Snapshot do time-travel, não o estado atual.</p>
        )}
        <ul className="grid max-h-72 grid-cols-[repeat(auto-fill,minmax(5rem,1fr))] gap-1.5 overflow-auto p-0.5">
          {disk.pages.map((page) => {
            const type = typeOf(page);
            const stored = PAGE_TYPES[page.disk_page_type].label;
            return (
              <li key={page.page_id}>
                <button
                  type="button"
                  data-testid={`disk-page-${page.page_id}`}
                  data-out-of-sync={page.out_of_sync}
                  title={`Página #${page.page_id}${page.out_of_sync ? " · disco defasado em relação à RAM" : ""} · abre a cópia do disco`}
                  onClick={() => onSelectPage(page.page_id)}
                  className={`h-full w-full cursor-pointer rounded border p-1 text-left font-mono text-[10px] hover:brightness-150 ${PAGE_TYPES[type].tone} ${page.out_of_sync ? "outline-2 outline-amber-400 outline-dashed -outline-offset-2" : ""}`}
                >
                  <span className="flex justify-between">
                    <span className="text-xs">#{page.page_id}</span>
                    {page.out_of_sync && <span className="text-amber-300">≠</span>}
                  </span>
                  <span className="block">{PAGE_TYPES[type].label}</span>
                  {page.in_ram && page.ram_page_type !== page.disk_page_type && (
                    <span className="block text-slate-500">disco: {stored}</span>
                  )}
                </button>
              </li>
            );
          })}
        </ul>
        <ul className="flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-slate-400" aria-label="Legenda">
          {Object.values(PAGE_TYPES).map(({ label, tone }) => (
            <li key={label} className="flex items-center gap-1">
              <span className={`size-2.5 rounded-sm border ${tone}`} />
              {label}
            </li>
          ))}
          <li className="flex items-center gap-1">
            <span className="size-2.5 rounded-sm border border-dashed border-amber-400" />
            Defasada (RAM ≠ Disco)
          </li>
        </ul>
        <p className="text-[11px] text-slate-500">Clicar em um bloco abre a cópia do disco.</p>
      </div>
    </section>
  );
}
