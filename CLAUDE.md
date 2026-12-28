# GlassDB

Motor de banco de dados em Rust, com CLI nativo e uma versão WebAssembly que alimenta o Raio-X no navegador. Formatos, caminho de escrita, recovery e telemetria estão em `ARCHITECTURE.md`; leia a seção correspondente antes de mexer nessas áreas.

## Comandos

```sh
bash scripts/check.sh              # fmt, clippy, testes, WASM release e build web; a CI roda o mesmo script

cargo test -p glassdb-engine wal   # só um grupo de testes
wasm-pack build crates/wasm --target web --release   # antes de qualquer comando em web/, que importa o pacote gerado
```

Os testes E2E ficam fora do `check.sh` por serem mais lentos, mas a CI os exige. Eles usam o build de produção, então rode o `check.sh` antes:

```sh
cd web
npx playwright install chromium    # só na primeira vez
npm run test:e2e
```

## Decisões que o código não explica

- **O formato binário está congelado na versão 1** (`ARCHITECTURE.md`, seções 2 e 3). Mudar offset, tamanho, endianness ou tipo de registro faz bancos já criados deixarem de abrir. Se um teste de layout falhar, corrija o código, não o teste: ajustar os dois juntos deixa a CI verde com um formato incompatível. Uma mudança de formato precisa ser combinada antes.
- **Uma página `dirty` só vai para o `.db` depois do `sync()` do seu frame no WAL.** Sem isso, uma queda de energia deixa no arquivo uma mudança que o recovery não sabe refazer.
- **O log é NO-STEAL e só de redo.** Páginas não commitadas ficam na memória da transação (`overlay.rs`) até o `sync()` do `COMMIT`. Não existe undo, então uma página que vazasse antes disso não poderia ser desfeita.
- **O `engine` compila para `wasm32-unknown-unknown` e faz toda I/O por `StorageBackend` e `WalBackend`.** O navegador roda o mesmo motor; acesso direto a arquivo quebra essa versão e escapa da simulação de falhas.
- **O `engine` não usa crates de banco, de B-Tree ou de parser SQL.** Escrever essas partes do zero é o propósito do projeto.
- **`DbConfig` sempre aceita `max_keys_per_node` e `buffer_pool_capacity`.** Valores pequenos deixam splits e evictions visíveis na web sem alterar as páginas de 4096 bytes. O `max_keys_per_node` gravado na criação prevalece ao reabrir, porque a árvore em disco já segue esse limite.
- **Código de produção devolve `Result<T, GlassError>` em vez de usar `unwrap()`.** Um panic no WASM derruba a sessão do navegador.
- **A UI só mostra o que vem de `inspectState()` e dos `TraceEvent`.** O Raio-X existe para mostrar o motor real; um estado calculado no frontend poderia divergir dele sem ninguém notar.
- **O visual é escuro, técnico e discreto**, com fonte monoespaçada para hex, SQL e LSN, porque a tela já é densa em dados.

## Quando uma tarefa está pronta

- `scripts/check.sh` passa, e os E2E também se a mudança afeta `web/` ou `crates/wasm`.
- Comportamento novo tem teste. Se envolve escrita, inclui um caso em `wal/crash_tests.rs`, porque só uma queda simulada revela erro de durabilidade.
- `CHANGELOG.md` descreve o que muda para quem usa.
- O trabalho está em uma branch com PR, com commits no padrão Conventional Commits.

Push na `main`, tags, releases e merge ficam com o mantenedor: a `main` publica o site e uma tag `v*.*.*` publica binários, que não dá para recolher depois de baixados.
