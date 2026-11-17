// Real-browser verification of the connection-stats card (刀12).
//
// Runs against a live private hub (+ node) exactly like
// `verify-private-workbench.ts` does: real Chrome, real bootstrap-code login,
// real per-tab hub WSS links. No mocks. What is pinned here:
//
//   S1  the overview shows the 连接 card with five non-empty decimal readouts
//       (在线 / 累计接受 / 累计关闭 / 问候往返 / 共享文件), fed by
//       GET /private/connections — one single source shared with client/status.
//   S2  a second tab on the SAME cookie is a second hub link (ticket per tab):
//       在线 +1, 累计接受 +1; closing it: 在线 back down, 累计关闭 +1.
//       accepted/closed never go negative and never move on the wrong side.
//
// Prerequisites (same shape as verify-private-workbench.ts):
//   CONEX_VERIFY_ORIGIN   private hub origin (http://127.0.0.1:18787)
//   CONEX_HOST_BIN        conex-host binary (for private-bootstrap)
//   CONEX_HUB_CONFIG      hub.toml path (for private-bootstrap)
//
// The hub caches web assets into memory at startup: after any frontend change
// rebuild `web/dist` and restart the hub BEFORE running this script.

import { chromium, type Browser, type BrowserContext, type Page } from "playwright";
import { spawnSync } from "node:child_process";

const origin = process.env.CONEX_VERIFY_ORIGIN ?? "http://127.0.0.1:18787";
const hostBin = process.env.CONEX_HOST_BIN ?? "target/debug/conex-host";
const hubConfig = process.env.CONEX_HUB_CONFIG ?? "";
const failures: string[] = [];
const notes: string[] = [];

function check(condition: boolean, description: string): void {
  if (condition) {
    notes.push(`ok   ${description}`);
  } else {
    failures.push(description);
    notes.push(`FAIL ${description}`);
  }
  console.log(notes[notes.length - 1]);
}

function mintBootstrapCode(): string {
  if (!hubConfig) throw new Error("CONEX_HUB_CONFIG is required");
  const result = spawnSync(hostBin, ["private-bootstrap", `--config=${hubConfig}`], {
    encoding: "utf8",
  });
  if (result.status !== 0) {
    throw new Error(`private-bootstrap failed: ${result.stderr}`);
  }
  const code = result.stdout.trim();
  if (code.length !== 43) throw new Error(`bootstrap code malformed: ${code.length} chars`);
  return code;
}

const VERIFY_PASSWORD = "chrome-verify-0password";

async function login(page: Page, code: string): Promise<void> {
  lastPage = page;
  page.on("console", (message) => {
    if (message.type() === "error") {
      consoleTail.push(message.text().slice(0, 200));
      if (consoleTail.length > 20) consoleTail.shift();
    }
  });
  await page.goto(origin, { waitUntil: "domcontentloaded" });
  const codeField = page.getByRole("textbox", { name: "引导码" });
  try {
    await codeField.waitFor({ timeout: 5000 });
  } catch {
    await page.getByRole("button", { name: /使用引导码登录/ }).click();
    await codeField.waitFor({ timeout: 15000 });
  }
  await codeField.fill(code);
  await page.getByRole("button", { name: "登录", exact: true }).click();
  const username = page.getByPlaceholder(/字母、数字/);
  try {
    await username.waitFor({ timeout: 10_000 });
  } catch {
    return; // 未出现建号/重密表单：已直接进入工作台。
  }
  await username.fill("admin");
  const passwords = page.locator("input[type=password]");
  await passwords.nth(0).fill(VERIFY_PASSWORD);
  await passwords.nth(1).fill(VERIFY_PASSWORD);
  await page.getByRole("button", { name: /(创建并进入|重置并进入)/ }).click();
}

/** 卡片读数直接从 DOM 取——页面显示的就是用户看到的真实数据。 */
function readStat(page: Page, testId: string): Promise<string> {
  return page.evaluate((id) => {
    return (
      document.querySelector(`[data-testid="${id}"]`)?.textContent?.trim() ?? ""
    );
  }, testId);
}

/** 等待某个读数变为给定文本(卡片每 10 秒轮询一次,留足两轮余量)。 */
async function waitForStat(page: Page, testId: string, expected: string, timeout = 25_000): Promise<void> {
  await page.waitForFunction(
    ({ id, want }) =>
      document.querySelector(`[data-testid="${id}"]`)?.textContent?.trim() === want,
    { id: testId, want: expected },
    { timeout },
  );
}

function statInt(raw: string): number {
  const first = raw.split(/[^\d]+/)[0] ?? "";
  const value = Number(first);
  if (!Number.isFinite(value)) throw new Error(`readout is not a decimal number: ${raw}`);
  return value;
}

/** 释放私有会话槽位：hub 会话表有界,验收不留下占用。 */
async function logout(page: Page): Promise<void> {
  await page.evaluate(async () => {
    const csrf = localStorage.getItem("conex.private.csrf.v1") ?? "";
    await fetch("/web/logout", {
      method: "POST",
      credentials: "include",
      headers: { "x-csrf-token": csrf },
    }).catch(() => undefined);
    localStorage.removeItem("conex.private.csrf.v1");
  });
}

const consoleTail: string[] = [];
let lastPage: Page | null = null;

async function dumpDiagnostics(): Promise<void> {
  console.log("--- diagnostics ---");
  consoleTail.forEach((line) => console.log(`console: ${line}`));
  if (lastPage) {
    try {
      await lastPage.screenshot({ path: "/tmp/conex-chrome/fail-conn-stats.png", fullPage: true });
      const body = await lastPage.evaluate(() => document.body.innerText);
      console.log(body.split("\n").slice(-30).join("\n"));
    } catch {
      // 页面可能已关闭；console 环已足够。
    }
  }
}

async function main(): Promise<void> {
  // channel chrome: drive the installed Google Chrome (the playwright CDN
  // is unreachable here; installed Chrome is equivalent for this purpose).
  const browser = await chromium.launch({ channel: "chrome" });
  try {
    await scenarioCard(browser);
    await scenarioSecondTab(browser);
  } catch (error) {
    await dumpDiagnostics();
    throw error;
  } finally {
    await browser.close();
  }
  console.log(`\n${notes.length - failures.length}/${notes.length} checks passed`);
  if (failures.length > 0) {
    console.error(`FAILED:\n${failures.map((f) => `  - ${f}`).join("\n")}`);
    process.exit(1);
  }
}

/** S1:登录 → 总览 → 连接卡出现且五个读数为非空十进制数。 */
async function scenarioCard(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, mintBootstrapCode());
  await page.getByRole("heading", { name: /私有工作台/ }).waitFor({ timeout: 15000 });
  await page.getByTestId("connections-card").waitFor({ timeout: 15000 });
  check(true, "the overview renders the 连接 card after login");
  // 第一个数字到达需要一次 /private/connections 往返(挂载即取)。
  await page.waitForFunction(
    () =>
      (document.querySelector('[data-testid="conn-clients-online"]')?.textContent ?? "").trim() !== "",
    undefined,
    { timeout: 15000 },
  );
  const readouts: Array<[string, string]> = [
    ["conn-clients-online", "在线"],
    ["conn-accepted-total", "累计接受"],
    ["conn-closed-total", "累计关闭"],
    ["conn-hello-total", "问候往返"],
    ["conn-shared-total", "共享文件"],
  ];
  for (const [testId, label] of readouts) {
    const value = await readStat(page, testId);
    const nonEmpty = value.length > 0;
    const numeric = /^\d+/.test(value) || /^\d+ 个/.test(value);
    check(nonEmpty && numeric, `${label} readout is a non-empty number (got "${value}")`);
  }
  // 本标签页自己的链路就绪后,在线数如实变成 1:计数来自真实链路,不是常量。
  await waitForStat(page, "conn-clients-online", "1");
  check(true, "the tab's own hub link counts itself online (在线=1)");
  await page.screenshot({
    path: "docs/verification/assets/connection-stats-01-overview.png",
    fullPage: true,
  });
  await logout(page);
  await context.close();
}

/** S2:同 cookie 第二标签页 = 第二条链路 → 在线+1、累计接受+1;关闭 → 回落、累计关闭+1。 */
async function scenarioSecondTab(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, mintBootstrapCode());
  await page.getByRole("heading", { name: /私有工作台/ }).waitFor({ timeout: 15000 });
  await waitForStat(page, "conn-clients-online", "1");
  const acceptedBefore = statInt(await readStat(page, "conn-accepted-total"));
  const closedBefore = statInt(await readStat(page, "conn-closed-total"));

  // 同 cookie 同 context 的第二个标签页:票据按标签页铸造,即第二条链路。
  const second = await context.newPage();
  lastPage = second;
  await second.goto(origin, { waitUntil: "domcontentloaded" });
  await second.getByRole("heading", { name: /私有工作台/ }).waitFor({ timeout: 15000 });
  await waitForStat(second, "conn-clients-online", "2");
  check(true, "the second tab's own card shows 在线=2 (two links on one cookie)");
  // 第一个标签页 ≤10s 轮询到同一事实;两个标签读同一单源。
  await waitForStat(page, "conn-clients-online", "2");
  check(true, "the first tab's card follows the same single source (在线=2)");
  await waitForStat(page, "conn-accepted-total", String(acceptedBefore + 1));
  check(true, "累计接受 +1 for the second link");
  await page.screenshot({
    path: "docs/verification/assets/connection-stats-02-second-tab.png",
    fullPage: true,
  });

  // 关闭第二标签页:第二条链路随 socket 断开而结束。
  await second.close();
  await waitForStat(page, "conn-clients-online", "1");
  check(true, "在线回落到 1 after the second tab closes");
  await waitForStat(page, "conn-closed-total", String(closedBefore + 1));
  check(true, "累计关闭 +1 for the closed link");
  const acceptedAfter = statInt(await readStat(page, "conn-accepted-total"));
  const closedAfter = statInt(await readStat(page, "conn-closed-total"));
  check(
    acceptedAfter === acceptedBefore + 1 && closedAfter === closedBefore + 1,
    `accepted(${acceptedAfter}) >= closed(${closedAfter}) invariant holds`,
  );
  await logout(page);
  await context.close();
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
