import init, { GlassDbWasm, engine_version, ping } from "@wasm";
import type {
  CrashResponse,
  DbConfigInput,
  DbStateSnapshot,
  EngineVersion,
  ExecuteResponse,
  PageHexInspection,
  PageSource,
  PingResponse,
  RecoverResponse,
  ResetResponse,
} from "../types/glassdb";

let loading: Promise<void> | undefined;
let database: GlassDbWasm | undefined;

/** Instancia o módulo WASM uma única vez. Uma falha permite tentar de novo. */
function load(): Promise<void> {
  loading ??= init().then(
    () => undefined,
    (error: unknown) => {
      loading = undefined;
      throw error;
    },
  );
  return loading;
}

/** Preserva como texto os inteiros que um `number` não representa. */
function keepBigIntegers(_key: string, value: unknown, context?: { source?: string }): unknown {
  const source = context?.source;
  if (typeof value === "number" && source && !Number.isSafeInteger(value) && /^-?\d+$/.test(source)) {
    return source;
  }
  return value;
}

function parse<T>(json: string): T {
  return JSON.parse(json, keepBigIntegers) as T;
}

function current(): GlassDbWasm {
  if (!database) throw new Error("banco de dados ainda não foi criado");
  return database;
}

/** O motor lança uma string; falhas do próprio WASM lançam `Error`. */
export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export const glassDb = {
  /** Carrega o WASM e cria o banco, se ainda não existir. */
  async createDb(config?: DbConfigInput): Promise<void> {
    await load();
    database ??= new GlassDbWasm(config ? JSON.stringify(config) : undefined);
  },
  getVersion(): EngineVersion {
    return engine_version();
  },
  ping(): PingResponse {
    return ping() as PingResponse;
  },
  execute(sql: string): ExecuteResponse {
    return parse(current().execute(sql));
  },
  inspectState(): DbStateSnapshot {
    return parse(current().inspectState());
  },
  simulateCrash(): CrashResponse {
    return parse(current().simulateCrash());
  },
  recover(): RecoverResponse {
    return parse(current().recover());
  },
  getPageHex(pageId: number, source: PageSource): PageHexInspection {
    return parse(current().getPageHex(pageId, source));
  },
  reset(config?: DbConfigInput): ResetResponse {
    return parse(current().reset(config ? JSON.stringify(config) : undefined));
  },
};
