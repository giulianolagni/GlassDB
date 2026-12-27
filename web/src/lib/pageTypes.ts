import type { PageType } from "../types/glassdb";

/** Nome curto e cores de cada tipo de página. */
export const PAGE_TYPES: Record<PageType, { label: string; tone: string }> = {
  HEADER: { label: "HEADER", tone: "border-indigo-400/50 bg-indigo-950/40 text-indigo-200" },
  INTERNAL: { label: "INTERNAL", tone: "border-violet-400/50 bg-violet-950/40 text-violet-200" },
  LEAF: { label: "LEAF", tone: "border-cyan-500/50 bg-cyan-950/40 text-cyan-200" },
  FREE: { label: "FREE", tone: "border-slate-600 bg-canvas text-slate-400" },
  UNALLOCATED: { label: "VAZIA", tone: "border-line bg-canvas text-slate-500" },
};
