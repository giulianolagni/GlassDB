import { expect, test as base, type Page } from "@playwright/test";

/** Todo teste falha se a página emitir `console.error` ou `pageerror`. */
const test = base.extend<{ consoleErrors: void }>({
  consoleErrors: [
    async ({ page }, use) => {
      const errors: string[] = [];
      page.on("console", (message) => {
        if (message.type() === "error") errors.push(`console: ${message.text()}`);
      });
      page.on("pageerror", (error) => errors.push(`pageerror: ${error.message}`));
      await use();
      expect(errors).toEqual([]);
    },
    { auto: true },
  ],
});

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(page.getByTestId("db-status")).toHaveText("ONLINE");
});

const tree = (page: Page) => page.getByTestId("btree-svg");

const activeFrame = (page: Page) => page.locator('[data-testid="wal-entry"][data-active="true"]');

/** Vai ao primeiro passo do time-travel com o evento pedido. */
async function gotoEvent(page: Page, type: string) {
  await page.locator(`[data-event="${type}"]`).first().click();
  await expect(page.getByTestId("timetravel-card")).toContainText(type);
}

async function runSql(page: Page, sql: string) {
  await page.getByTestId("sql-editor").fill(sql);
  await page.getByRole("button", { name: "Executar", exact: true }).click();
}

const resultRows = (page: Page) => page.getByTestId("sql-results").locator("table").last().locator("tbody tr");

const items = (from: number, to: number) =>
  Array.from({ length: to - from + 1 }, (_, i) => [String(from + i), `item ${from + i}`].join("\t"));

test("carregamento inicial", async ({ page }) => {
  await expect(page.getByTestId("engine-version")).toHaveText("v1.0.0");
  await expect(page.getByTestId("btree-empty")).toContainText("Árvore vazia");
  await expect(page.getByTestId("wal-timeline-panel")).toContainText("Nenhum frame no log.");
  await expect(page.getByTestId("btn-recover")).toBeDisabled();
});

test("preset split: cascata até a profundidade 3", async ({ page }) => {
  await page.getByTestId("preset-split").click();
  // Raiz e ao menos um filho interno: três níveis com as folhas.
  await expect(tree(page).locator('[aria-label^="INTERNAL"]')).toHaveCount(3);
  await expect(tree(page).locator('[aria-label^="LEAF"]')).not.toHaveCount(0);
  await expect(page.getByText("profundidade", { exact: true }).locator("+ dd")).toHaveText("3");
  await gotoEvent(page, "NodeSplit");
  await expect(page.locator('[data-event="NodeSplit"]')).not.toHaveCount(0);

  await gotoEvent(page, "WalAppend");
  await expect(activeFrame(page)).toHaveCount(1);
  await gotoEvent(page, "WalSync");
  await expect(activeFrame(page)).toContainText("COMMIT");
});

test("preset evict: o LRU despeja páginas", async ({ page }) => {
  await page.getByTestId("preset-evict").click();
  await expect(page.getByTestId("buffer-pool-panel")).toContainText("4/4 frames");
  await expect(page.getByTestId("pool-evictions")).toHaveText(/^[1-9]\d*$/);
  await gotoEvent(page, "BufferEvict");
});

test("preset crash: recovery devolve todas as linhas", async ({ page }) => {
  await page.getByTestId("preset-crash").click();
  await expect(page.getByTestId("db-status")).toHaveText("CRASHED");
  await expect(page.getByTestId("crash-banner")).toContainText(/perdidas\): #\d/);
  await expect(page.getByTestId("buffer-pool-panel")).toContainText("0/6 frames");
  await expect(page.getByTestId("btree-empty")).toBeVisible();
  await expect(page.getByTestId("wal-entry").filter({ hasText: "COMMIT" })).toHaveCount(6);
  await expect(page.getByRole("button", { name: "Executar", exact: true })).toBeDisabled();
  await expect(page.getByTestId("btn-checkpoint")).toBeDisabled();
  await expect(page.getByTestId("btn-recover")).toBeEnabled();

  await page.getByTestId("btn-recover").click();
  await expect(page.getByTestId("db-status")).toHaveText("ONLINE");
  await expect(page.getByTestId("crash-banner")).toHaveCount(0);
  await expect(page.getByTestId("recovery-report")).toContainText(/replayed_pages: [1-9]/);
  await expect(page.locator('[data-event="RecoveryStart"]')).toHaveCount(1);
  await gotoEvent(page, "RecoveryReplay");
  await expect(activeFrame(page)).toHaveCount(1);
  await expect(page.getByTestId("btree-empty")).toContainText("ainda está reaplicando o WAL");
  await expect(page.getByTestId("btree-empty")).not.toContainText("religue");

  await runSql(page, "SELECT * FROM usuarios;");
  await expect(resultRows(page)).toHaveText(items(1, 5), { useInnerText: true });
});

test("crash manual e checkpoint", async ({ page }) => {
  await page.getByTestId("preset-split").click();
  await page.getByTestId("btn-checkpoint").click();
  await expect(page.getByTestId("wal-timeline-panel")).toContainText("CHECKPOINTED");
  await gotoEvent(page, "CheckpointFlush");
  await expect(activeFrame(page)).toHaveCount(1);
  await expect(activeFrame(page)).toContainText("CHECKPOINT");
  await page.getByTestId("btn-simulate-crash").click();
  await expect(page.getByTestId("db-status")).toHaveText("CRASHED");
  // Depois do checkpoint, o disco já tem a árvore inteira.
  await expect(tree(page).locator('[aria-label^="INTERNAL"]')).toHaveCount(3);
  await page.getByTestId("btn-recover").click();
  await expect(page.getByTestId("db-status")).toHaveText("ONLINE");
  await runSql(page, "SELECT * FROM usuarios;");
  await expect(resultRows(page)).toHaveText(items(1, 10), { useInnerText: true });
});

test("preset range: scan pelas folhas encadeadas", async ({ page }) => {
  await page.getByTestId("preset-range").click();
  await expect(resultRows(page)).toHaveText(items(3, 10), { useInnerText: true });
  await expect(page.getByTestId("leaf-link")).not.toHaveCount(0);
  expect(await page.locator('[data-testid="leaf-link"][data-on-path="true"]').count()).toBeGreaterThanOrEqual(2);
});

test("hex inspector", async ({ page }) => {
  await page.getByTestId("preset-split").click();
  await page.getByTestId("btn-checkpoint").click();
  await page.getByTestId("disk-page-map").getByTestId("disk-page-1").click();

  const modal = page.getByTestId("hex-inspector-modal");
  await expect(modal).toContainText("4096 bytes");
  await expect(modal.getByRole("list", { name: "Regiões da página" })).toBeVisible();
  await expect(modal.getByTestId("hex-region-Header")).toBeVisible();

  await modal.getByTestId("hex-source-ram").click();
  await expect(modal.getByTestId("hex-source-ram")).toHaveAttribute("aria-pressed", "true");
  await modal.getByTestId("hex-source-disk").click();
  await expect(modal.getByTestId("hex-source-disk")).toHaveAttribute("aria-pressed", "true");

  await modal.getByTestId("hex-close").click();
  await expect(modal).toHaveCount(0);
});
