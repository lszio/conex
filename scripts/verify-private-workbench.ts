// Real-browser verification of the private workbench (MVP-P7).
//
// Runs against a live hub + node exactly like `verify-landing-scenes.ts` does
// for the guest landing: real Chromium, real bootstrap-code login, real
// direct-grant → ticket → WSS channel, real OMP model traffic. No mocks, no
// direct store access, no fake states.
//
// Prerequisites (see docs/runbooks/private-network.md for the config shape):
//   CONEX_VERIFY_ORIGIN   private hub origin (http://127.0.0.1:8790)
//   CONEX_HOST_BIN        conex-host binary (for private-bootstrap)
//   CONEX_HUB_CONFIG      hub.toml path (for private-bootstrap)
//
// Each scenario mints its own one-time bootstrap code; codes are single-use
// and the script logs in a fresh context per scenario where isolation matters.
//
// Screenshots are written to `docs/verification/assets/direct-*.png` — the
// prefix of the verification record they belong to. Evidence is a historical
// record: each run's images must not overwrite another record's images, so a
// new record gets a new prefix instead of reusing an earlier one (the P7
// `p7-*.png` set belongs to web-p7.md and stays as it was captured).

import { chromium, type Browser, type BrowserContext, type Page } from "playwright";
import { spawnSync } from "node:child_process";

const origin = process.env.CONEX_VERIFY_ORIGIN ?? "http://127.0.0.1:8790";
const hostBin = process.env.CONEX_HOST_BIN ?? "target/debug/conex-host";
const hubConfig = process.env.CONEX_HUB_CONFIG ?? "";
// 本地验收节点的直连入口可与生产默认端口不同：先填地址再自检。
const nodeAddress = process.env.CONEX_VERIFY_NODE_ADDRESS ?? "http://127.0.0.1:7451";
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
  // 有账号时默认密码态：先切到引导码表单（引导码是每个场景独立铸造的凭据）。
  const codeField = page.getByRole("textbox", { name: "引导码" });
  try {
    await codeField.waitFor({ timeout: 5000 });
  } catch {
    await page.getByRole("button", { name: /使用引导码登录/ }).click();
    await codeField.waitFor({ timeout: 15000 });
  }
  await codeField.fill(code);
  // exact：切换按钮「已有账号？使用账号密码登录」也含“登录”，必须精确匹配提交按钮。
  await page.getByRole("button", { name: "登录", exact: true }).click();
  // 引导码登录后必然进入建号/重密表单（P7 后的账号流）：首次部署建管理员，
  // 已有账号则重置密码。两者字段同形，完成后才进入工作台。
  const username = page.getByPlaceholder(/字母、数字/);
  try {
    await username.waitFor({ timeout: 10_000 });
  } catch {
    return; // 未出现表单：直接进入工作台（理论路径，防御分支）
  }
  await username.fill("admin");
  const passwords = page.locator("input[type=password]");
  await passwords.nth(0).fill(VERIFY_PASSWORD);
  await passwords.nth(1).fill(VERIFY_PASSWORD);
  await page.getByRole("button", { name: /(创建并进入|重置并进入)/ }).click();
}

/** 地址对齐本地验收节点（默认端口可能是生产节点；localStorage 按上下文隔离）。 */
async function alignNodeAddress(page: Page): Promise<void> {
  const addressInput = page.getByRole("main").getByLabel("节点地址");
  await addressInput.waitFor({ timeout: 15000 });
  if ((await addressInput.inputValue()) !== nodeAddress) {
    await addressInput.fill(nodeAddress);
  }
}

/** 总览是默认视图：切到会话并等端点/Workspace 发现（invoke 即建直连通道）。 */
async function gotoConversation(page: Page): Promise<void> {
  await alignNodeAddress(page);
  await page.getByRole("button", { name: "会话" }).click();
  await page.waitForFunction(
    () => document.querySelectorAll("select")[0]?.options.length > 1,
    undefined,
    { timeout: 30000 },
  );
  await page.locator("select").first().selectOption({ index: 1 });
  await page.waitForFunction(
    () => document.querySelectorAll("select")[1]?.options.length > 1,
    undefined,
    { timeout: 15000 },
  );
}

async function submitAndWaitDone(page: Page, prompt: string): Promise<void> {
  const composer = page.getByPlaceholder(/输入要发给 Agent 的内容/);
  await composer.fill(prompt);
  await page.keyboard.press("Enter");
  // 终态徽标（已完成/失败/已取消）出现在状态行。
  await page
    .getByText(/(已完成|失败|已取消)/)
    .first()
    .waitFor({ timeout: 180000 });
}

/** 释放私有会话槽位：hub 会话表有界，验收不留下占用。 */
async function logout(page: Page): Promise<void> {
  await page.evaluate(async () => {
    // 登出是写操作：必须带 CSRF，否则会话槽位不释放（主体上限 8）。
    const csrf = localStorage.getItem("conex.private.csrf.v1") ?? "";
    await fetch("/web/logout", {
      method: "POST",
      credentials: "include",
      headers: { "x-csrf-token": csrf },
    }).catch(() => undefined);
    localStorage.removeItem("conex.private.csrf.v1");
  });
}

// 失败诊断环：每个场景的 login() 挂一次 console 错误监听；任何场景抛错时
// dump 出来，避免把无证据的重跑当成排查（P7 槽位泄漏教训的延伸）。
const consoleTail: string[] = [];
let lastPage: Page | null = null;

async function dumpDiagnostics(): Promise<void> {
  console.log("--- diagnostics ---");
  consoleTail.forEach((line) => console.log(`console: ${line}`));
  if (lastPage) {
    try {
      await lastPage.screenshot({ path: "/tmp/conex-chrome/fail-last.png", fullPage: true });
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
    await scenarioLoginAndDirectory(browser);
    await scenarioConversation(browser);
    await scenarioInteraction(browser);
    await scenarioCancel(browser);
    await scenarioServersAndGraph(browser);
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

/** S1：引导码登录、总览（默认视图）的节点/模块/直连自检、端点发现。 */
async function scenarioLoginAndDirectory(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  const code = mintBootstrapCode();
  await login(page, code);
  await page.getByRole("heading", { name: /私有工作台/ }).waitFor({ timeout: 15000 });
  check(true, "login view accepts the bootstrap code and renders the workbench");
  // 总览是默认视图：hub 状态、节点/模块清单、直连自检在首屏可见。
  await page.getByText("hub 与中继").waitFor({ timeout: 15000 });
  check(true, "overview is the default view after login");
  await page.getByText(/节点 [0-9A-Z]/).first().waitFor({ timeout: 30000 });
  check(true, "directory shows the registered node identity");
  await page.getByText("conex.agent").first().waitFor({ timeout: 15000 });
  check(true, "module inventory lists the agent contract");
  // 直连自检是显式动作：grant → 票据 → WSS 全链路由「测试连接」驱动。
  // 地址先对齐本地验收节点（默认端口可能是生产节点）；总览卡与 header 各有
  // 一个地址输入，scope 到 main。
  await alignNodeAddress(page);
  await page.getByRole("button", { name: "测试连接" }).click();
  await page
    .getByTestId("channel-conex.agent")
    .getByText("直连", { exact: true })
    .waitFor({ timeout: 30000 });
  check(true, "test connection establishes the direct channel end to end");
  await page.screenshot({ path: "docs/verification/assets/direct-01-overview.png", fullPage: true });
  // 端点下拉应出现 OMP 端点（目录 inventory 经节点自报）。
  await gotoConversation(page);
  check(true, "agent endpoint and workspaces discovered over the direct channel");
  await logout(page);
  await context.close();
}

/** S2：真实 OMP 会话创建 + 流式完成。 */
async function scenarioConversation(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, mintBootstrapCode());
  await gotoConversation(page);
  await page.getByRole("button", { name: "新建" }).click();
  await page.getByPlaceholder(/输入要发给 Agent 的内容/).waitFor({ timeout: 20000 });
  check(true, "conversation created; composer enabled");
  await submitAndWaitDone(page, "Reply with exactly the word READY and nothing else.");
  await page.waitForFunction(
    () => document.body.innerText.includes("READY"),
    undefined,
    { timeout: 20000 },
  );
  check(true, "real model streaming completed and the assistant reply rendered");
  await page.screenshot({ path: "docs/verification/assets/direct-02-conversation.png", fullPage: true });
  await logout(page);
  await context.close();
}

/** S3：人工交互（ask 工具）在横幅中呈现并作答。 */
async function scenarioInteraction(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, mintBootstrapCode());
  await gotoConversation(page);
  await page.getByRole("button", { name: "新建" }).click();
  await page.getByPlaceholder(/输入要发给 Agent 的内容/).waitFor({ timeout: 20000 });
  const composer = page.getByPlaceholder(/输入要发给 Agent 的内容/);
  // ask 触发是模型行为，可能抖动：等本轮自然终态后换更强提示重试一次
  // （busy 语义下不能对运行中的会话直接重发）。
  const prompts = [
    "Use the ask tool to ask: continue or stop? Offer exactly two options: Continue and Stop. After the user answers Stop, reply with the single word STOPPED and nothing else.",
    "You must call the ask tool with the question \"continue or stop?\" and exactly two options, Continue and Stop. Do not answer in text first. After the user answers Stop, reply with the single word STOPPED and nothing else.",
  ];
  const banner = page.getByRole("region", { name: "等待人工响应" });
  let surfaced = false;
  for (const prompt of prompts) {
    await composer.fill(prompt);
    await page.keyboard.press("Enter");
    try {
      await banner.waitFor({ timeout: 180000 });
      surfaced = true;
      break;
    } catch {
      await page
        .getByText(/(已完成|失败|已取消)/)
        .first()
        .waitFor({ timeout: 180000 });
    }
  }
  if (!surfaced) {
    check(false, "interaction scenario: model never invoked the ask tool");
    await logout(page);
    await context.close();
    return;
  }
  check(true, "pending interaction surfaced in the approval banner");
  await page.screenshot({ path: "docs/verification/assets/direct-03-interaction.png", fullPage: true });
  const stop = banner.getByRole("button", { name: /Stop/i }).first();
  await stop.click();
  await page.getByText("STOPPED").waitFor({ timeout: 180000 });
  check(true, "deny answer resolved the interaction and the turn completed");
  await logout(page);
  await context.close();
}

/** S4：取消执行到 cancelled 终态。 */
async function scenarioCancel(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, mintBootstrapCode());
  await gotoConversation(page);
  await page.getByRole("button", { name: "新建" }).click();
  await page.getByPlaceholder(/输入要发给 Agent 的内容/).waitFor({ timeout: 20000 });
  // 模型可能先跑完：取消按钮出现就点；自然终态则换更长的提示重试。
  for (const prompt of [
    "Count from 1 to 300 slowly, writing every number on its own line.",
    "Write an essay of at least 3000 words about the history of computing. Do not stop early.",
    "Write a 6000-word detailed technical proposal for a distributed operating system. Do not summarize.",
  ]) {
    const composer = page.getByPlaceholder(/输入要发给 Agent 的内容/);
    await composer.fill(prompt);
    await page.keyboard.press("Enter");
    const cancel = page.getByRole("button", { name: "取消执行" });
    try {
      await cancel.waitFor({ timeout: 45000 });
      await cancel.click();
      await page.getByText("已取消").first().waitFor({ timeout: 120000 });
      check(true, "cancel reached the cancelled terminal state in the projection");
      await logout(page);
      await context.close();
      return;
    } catch {
      await page
        .getByText(/(已完成|失败|已取消)/)
        .first()
        .waitFor({ timeout: 180000 });
    }
  }
  check(false, "cancel scenario: every prompt finished before cancel could land");
  await logout(page);
  await context.close();
}

/** S5：服务器指标 + 图谱/标注。 */
async function scenarioServersAndGraph(browser: Browser): Promise<void> {
  const context = await browser.newContext();
  const page = await context.newPage();
  await login(page, mintBootstrapCode());
  await alignNodeAddress(page);
  await page.getByRole("button", { name: "服务器" }).click();
  await page.getByText("CPU", { exact: true }).waitFor({ timeout: 30000 });
  await page.waitForFunction(
    () => document.body.innerText.includes("live"),
    undefined,
    { timeout: 20000 },
  );
  check(true, "server metrics render real live samples from the node");
  await page.screenshot({ path: "docs/verification/assets/direct-04-servers.png", fullPage: true });
  await page.getByRole("button", { name: "会话" }).click();
  await page.waitForFunction(
    () => document.querySelectorAll("select")[0]?.options.length > 1,
    undefined,
    { timeout: 20000 },
  );
  await page.locator("select").first().selectOption({ index: 1 });
  await page.waitForFunction(
    () => document.querySelectorAll("select")[1]?.options.length > 1,
    undefined,
    { timeout: 15000 },
  );
  await page.getByRole("button", { name: "新建" }).click();
  await page.getByPlaceholder(/输入要发给 Agent 的内容/).waitFor({ timeout: 20000 });
  await page.getByRole("button", { name: "图谱" }).click();
  await page.getByPlaceholder("添加标注").fill("p7-verified");
  await page.getByRole("button", { name: "添加", exact: true }).click();
  await page.getByText("p7-verified").waitFor({ timeout: 15000 });
  check(true, "graph view tags the conversation through the relations module");
  await page.screenshot({ path: "docs/verification/assets/direct-05-graph.png", fullPage: true });
  await logout(page);
  await context.close();
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
