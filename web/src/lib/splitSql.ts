export interface SqlStatement {
  /** Texto enviado ao motor, sem o `;`. */
  sql: string;
  /** Onde o trecho começa no editor (linha e coluna a partir de 1). */
  line: number;
  col: number;
}

/**
 * Separa por `;`, ignorando os que estão em strings `'...'` (com `''`) ou em
 * comentários `-- ...`, como faz o lexer do motor. Trechos só com espaços e
 * comentários são descartados. A validação continua toda no Rust.
 */
export function splitSql(source: string): SqlStatement[] {
  const statements: SqlStatement[] = [];
  let start = 0;
  let line = 1;
  let col = 1;
  let startLine = 1;
  let startCol = 1;
  let hasCode = false;
  let quoted = false;
  let comment = false;

  const chars = Array.from(source);
  let text = "";
  const flush = () => {
    if (hasCode) statements.push({ sql: text.slice(start), line: startLine, col: startCol });
  };

  for (let i = 0; i < chars.length; i++) {
    const c = chars[i] ?? "";
    let separator = false;
    if (comment) {
      comment = c !== "\n";
    } else if (quoted) {
      // `''` fecha e reabre em seguida, com o mesmo efeito.
      quoted = c !== "'";
    } else if (c === "-" && chars[i + 1] === "-") {
      comment = true;
    } else if (c === ";") {
      separator = true;
    } else if (c.trim() !== "") {
      hasCode = true;
      quoted = c === "'";
    }

    if (c === "\n") {
      line++;
      col = 1;
    } else {
      col++;
    }

    if (separator) {
      flush();
      text += c;
      start = text.length;
      startLine = line;
      startCol = col;
      hasCode = false;
    } else {
      text += c;
    }
  }
  flush();
  return statements;
}

/** Converte a posição de um erro do motor, relativa ao trecho, para o editor. */
export function locateError(message: string, statement: SqlStatement): string {
  return message.replace(
    /line (\d+), column (\d+) \(byte \d+\)/,
    (_match, line: string, col: string) => {
      const at = Number(line);
      const column = at === 1 ? statement.col + Number(col) - 1 : Number(col);
      return `line ${statement.line + at - 1}, column ${column}`;
    },
  );
}
