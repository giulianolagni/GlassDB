import { useEffect, useState } from "react";
import init, { engine_version, ping } from "@wasm";

type EngineStatus =
  | { kind: "loading" }
  | { kind: "connected"; version: string; pong: string }
  | { kind: "error"; message: string };

let enginePromise: Promise<void> | undefined;

/** Instantiates the WASM module once, even if the component mounts twice. */
function loadEngine(): Promise<void> {
  enginePromise ??= init().then(() => undefined);
  return enginePromise;
}

const INDICATOR: Record<EngineStatus["kind"], { label: string; dot: string }> = {
  loading: { label: "carregando WASM", dot: "bg-amber-400" },
  connected: { label: "conectado", dot: "bg-emerald-400" },
  error: { label: "falha", dot: "bg-red-400" },
};

export function App() {
  const [status, setStatus] = useState<EngineStatus>({ kind: "loading" });

  useEffect(() => {
    let active = true;

    loadEngine()
      .then(() => {
        if (active) {
          setStatus({
            kind: "connected",
            version: engine_version(),
            pong: ping(),
          });
        }
      })
      .catch((error: unknown) => {
        if (active) {
          setStatus({
            kind: "error",
            message: error instanceof Error ? error.message : String(error),
          });
        }
      });

    return () => {
      active = false;
    };
  }, []);

  const indicator = INDICATOR[status.kind];

  return (
    <main className="flex min-h-screen items-center justify-center p-6">
      <section className="w-full max-w-md rounded-lg border border-neutral-800 bg-neutral-900">
        <header className="border-b border-neutral-800 px-5 py-4">
          <h1 className="text-lg font-semibold tracking-tight">GlassDB</h1>
          <p className="text-sm text-neutral-400">Raio-X do motor de banco de dados</p>
        </header>

        <dl className="divide-y divide-neutral-800 font-mono text-sm">
          <Row term="status">
            <span role="status" className="inline-flex items-center gap-2">
              <span aria-hidden="true" className={`size-2 rounded-full ${indicator.dot}`} />
              {indicator.label}
            </span>
          </Row>
          {status.kind === "connected" && (
            <>
              <Row term="engine_version()">v{status.version}</Row>
              <Row term="ping()">{status.pong}</Row>
            </>
          )}
        </dl>

        {status.kind === "error" && (
          <p
            role="alert"
            className="border-t border-neutral-800 px-5 py-4 font-mono text-sm break-words text-red-300"
          >
            {status.message}
          </p>
        )}
      </section>
    </main>
  );
}

function Row({ term, children }: { term: string; children: React.ReactNode }) {
  return (
    <div className="flex justify-between gap-4 px-5 py-3">
      <dt className="text-neutral-400">{term}</dt>
      <dd>{children}</dd>
    </div>
  );
}
