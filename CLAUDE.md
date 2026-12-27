# CLAUDE.md — GlassDB

## Visão Geral
GlassDB é um motor de banco de dados escrito do zero em Rust com instrumentação de telemetria em tempo real, compilado para CLI nativo e WebAssembly (Raio-X interativo no navegador).

## Arquitetura do Workspace
- `crates/engine`: motor independente de plataforma (100% compatível com `wasm32-unknown-unknown`). Toda I/O passa por duas traits: `StorageBackend` (páginas do `.db`) e `WalBackend` (log). Os backends de memória existem em todos os alvos; `FileBackend` e `FileWalBackend` também ficam aqui, atrás de `cfg(not(target_arch = "wasm32"))`, e usam `File::sync_all()` (`fsync` real).
- `crates/cli`: REPL nativo (binário `glassdb`) sobre os backends de arquivo do engine; o log fica em `<db>.wal`.
- `crates/wasm`: camada fina com `wasm-bindgen` expondo comandos SQL, simulação de crash, recovery e inspeção de páginas/WAL/árvore em JSON.
- `web`: frontend React + TypeScript + Vite + Tailwind CSS em modo escuro minimalista.

Formatos detalhados, caminho de escrita, recovery e telemetria: ver `ARCHITECTURE.md`.

## Comandos
```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
wasm-pack build crates/wasm --target web --release   # antes de qualquer comando em web/

cd web
npm ci
npm run dev
npm run build      # inclui tsc --noEmit
npm run test:e2e   # Playwright, sobre o build de produção
```
Gate completo (PowerShell): `scripts/check-gate.ps1 -WasmRelease -IncludeWeb -IncludeE2E`.

## Contrato Binário (Imutável)
- **Endianness:** Little-Endian em todos os inteiros persistidos.
- **Tamanho fixo de página:** `4096` bytes (`PAGE_SIZE = 4096`).
- **Página 0 (Database Header):**
  - `[0..8]` Magic bytes: `b"GLASSDB\0"`
  - `[8..10]` Versão do formato: `u16` (`1`)
  - `[10..12]` Tamanho da página: `u16` (`4096`)
  - `[12..16]` `root_page_id`: `u32` (`0` se vazia)
  - `[16..20]` `page_count`: `u32`
  - `[20..24]` `freelist_head`: `u32` (`0` se vazia)
  - `[24..28]` `max_keys_per_node`: `u32` (configurável; modo didático = 3 ou 4, modo nativo = capacidade máxima da página)
  - `[28..36]` `last_checkpoint_lsn`: `u64`
  - `[36..4096]` Schema/catálogo serializado + espaço reservado zerado.
- **Header comum das Páginas B+Tree (`[0..16]`):**
  - `[0]` `page_type`: `u8` (`1` = Internal, `2` = Leaf, `3` = Free)
  - `[1]` `flags`: `u8`
  - `[2..4]` `num_keys`: `u16`
  - `[4..8]` `parent_page_id`: `u32` (`0` para raiz)
  - `[8..12]` `next_leaf_page_id`: `u32` (usado em Leaf para range scan; `0` se última)
  - `[12..16]` `free_space_offset`: `u32`
- **Frames do WAL (sequencial):**
  - `lsn: u64` | `tx_id: u64` | `record_type: u8` (`1=BEGIN, 2=PAGE_WRITE, 3=COMMIT, 4=ROLLBACK, 5=CHECKPOINT`) | `page_id: u32` | `payload_len: u32` | `payload: [u8]` | `crc32: u32` (calculado sobre todos os campos anteriores do frame).
- **Regra WAL (Write-Ahead Logging):**
  - Nenhuma página `dirty` pode ser gravada no arquivo `.db` antes de seu frame WAL estar persistido via `sync()`.
- **NO-STEAL, redo-only:** páginas não commitadas ficam só na memória da transação (`overlay.rs`) e só entram no buffer pool compartilhado após o `sync()` do `COMMIT`. Não há undo.

## Restrições Técnicas
- **Proibido** em `crates/engine`: qualquer crate de banco de dados, B-Tree pronta ou parser SQL externo.
- **Zero warnings:** `cargo clippy --all-targets -- -D warnings` deve passar limpo.
- **Sem `unwrap()` em código de produção:** usar `Result<T, GlassError>` com erros descritivos.
- **Modo Didático vs Nativo:** `DbConfig` sempre aceita `max_keys_per_node` e `buffer_pool_capacity` para facilitar visualização de *splits* e *evictions* na web sem quebrar a realidade dos blocos de 4096 bytes. `max_keys_per_node` tem mínimo 2 e padrão nativo 339 (`MAX_INTERNAL_KEYS`); o valor gravado na criação do banco prevalece ao reabrir.

## Diretrizes de UI (`web/`)
- Visual **dark mode minimalista e técnico** (fundo grafite/carvão, contraste alto, fontes monoespaçadas para hex/SQL/LSN, sem neon exagerado ou poluição visual).
- Todos os estados exibidos (árvore, buffer pool LRU, hex da página, timeline WAL) vêm exclusivamente de `inspectState()` (`inspect_state` em Rust) e `TraceEvent` gerados pelo motor WASM.

## Padrões de Git
- Conventional Commits em inglês ou português consistente (`feat(engine): ...`, `test(wal): ...`, `feat(web): ...`).
- Nunca commitar arquivos `target/`, `node_modules/`, `pkg/` gerados ou arquivos `.db` temporários.
