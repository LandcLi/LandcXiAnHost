/**
 * 窗口级验证：**宿主窗口里真的把插件面板画出来了**。
 *
 * ## 它补的是哪个洞
 *
 * `equiv-note-plugin.sh` 验到「面板随包落地、脚本语法通过」，`check-desktop-host.sh`
 * 的 `--e2e` 是**无头**的（不建窗）。两者都到不了「浏览器里渲染成什么样」——
 * 于是阶跃 4 出口条件一只能写「部分成立」。这份补的就是那一段：
 * 建真窗口 → 用 DevTools 协议读 DOM → 走用户真的会点的路（详情 → 同意 → 切 tab）。
 *
 * ## 为什么读 DOM 而不是截图
 *
 * 截图判读要用像素猜结构（LandcNote 2026-11 踩过：点击坐标估差 5px 就只是选中行）。
 * WebView2 支持 DevTools 协议，「面板里有没有这两条笔记」就是一次
 * `iframe.contentDocument.body.innerText` 的字符串查找，没有猜的成分。
 *
 * ## 断言的形状（防「空结果也能过」）
 *
 * - 每条「出现了 X」都配一条「不该出现的没出现」：夹具写两条真笔记，另写一条
 *   到**另一个库**，断言面板里找不到它 —— 证明面板读的是插件自己的库。
 * - 点 tab 之前先断言 iframe **不存在**，点之后才存在 —— 否则「有 iframe」可能
 *   是上一次渲染留下的。
 *
 * ## 会动真实数据目录（有备份、收工还原）
 *
 * Tauri 的 `app_data_dir()` 是 `%APPDATA%\landc.xian.host`，没有环境变量能改。
 * 开工前把整个目录改名为 `landc.xian.host.verify-backup`，收工还原。
 * **本脚本只碰这一个精确路径**，不递归删 `%APPDATA%` 下别的任何东西。
 *
 * 用法：node tooling/window-verify.mjs [--exe <路径>] [--port 9334] [--cdp-timeout 30000] [--keep-data]
 * 退出码：0 全过｜1 有失败｜2 环境不满足
 */
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(HERE, "..");
const NOTE = process.env.LANDCNOTE_REPO || resolve(REPO, "../LandcNote");
const WIN = process.platform === "win32";
const argOf = (name, dflt) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 && process.argv[i + 1] ? process.argv[i + 1] : dflt;
};
const EXE =
  argOf("exe", null) ||
  join(REPO, "host-tauri/src-tauri/target/debug", WIN ? "landc-xian-host.exe" : "landc-xian-host");
const PORT = Number(argOf("port", "9334"));
const CDP_TIMEOUT = Number(argOf("cdp-timeout", "30000"));
const KEEP = process.argv.includes("--keep-data");
// 变异模式：故意把某处弄坏，看断言会不会红。
//
// 为什么必须做：这套断言最容易出的错是「空结果也能过」—— 面板画了个空列表、
// iframe 存在但里面啥都没有，一条「有标题」的断言在什么都没渲染时也可能因为
// 写法宽松而变绿。基线全绿证明不了它有效，只有「注错之后仍绿」才暴露漏检。
//   用法：node tooling/window-verify.mjs --mutate no-fixture    （不写夹具 → 应红）
//         node tooling/window-verify.mjs --mutate broken-panel  （面板不调 note.list → 应红）
const MUTATE = argOf("mutate", null);
if (MUTATE && !["no-fixture", "broken-panel"].includes(MUTATE)) {
  console.error(`未知变异：${MUTATE}（可选 no-fixture / broken-panel）`);
  process.exit(2);
}
const INSTALL_PROBE = join(REPO, "rust/target/debug/examples", WIN ? "note_install_probe.exe" : "note_install_probe");
// D124：桌面端=插件端，界面只有一份 webui/index.html
const NOTE_PANEL = join(NOTE, "rust/note-plugin/webui/index.html");
const NOTE_PACK = join(NOTE, "tooling/pack-plugin.sh");
const NOTE_CLI = join(NOTE, "rust/target/debug/examples", WIN ? "note-ctl.exe" : "note-ctl");
// 包打在系统临时目录：装的是**打包脚本产出的真包**，不是这里现拼的一份。
const PLUGIN_ZIP = join(tmpdir(), "landc-note-window-verify.zip");

if (!WIN || !process.env.APPDATA) {
  console.error("这个脚本只处理 Windows（%APPDATA% 定位数据目录）");
  process.exit(2);
}
for (const [what, p] of [
  ["桌面宿主", EXE],
  ["安装探针", INSTALL_PROBE],
  ["插件打包脚本", NOTE_PACK],
  ["note 面板 html", NOTE_PANEL],
  ["note-ctl", NOTE_CLI],
]) {
  if (!existsSync(p)) {
    console.error(`找不到${what}：${p}\n先跑 tooling/check-desktop-host.sh，并构建 LandcNote 的 note-ctl（cargo build -p core-note --example note-ctl）`);
    process.exit(2);
  }
}

let ok = 0;
let bad = 0;
const pass = (d) => {
  ok += 1;
  console.log(`  \x1b[32m✔\x1b[0m ${d}`);
};
const fail = (d, want, got) => {
  bad += 1;
  console.log(`  \x1b[31m✗\x1b[0m ${d}\n      期望：${want}\n      实际：${got}`);
};
const eq = (d, want, got) => (String(want) === String(got) ? pass(d) : fail(d, want, got));
const truthy = (d, v) => (v ? pass(d) : fail(d, "真值", JSON.stringify(v)));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const echo = (s) => console.log(s);
const readFileSyncText = (p) => readFileSync(p, "utf8");

// ---------------------------------------------------------------------------
// 数据目录：备份 → 造夹具 → 收工还原
// ---------------------------------------------------------------------------
const DIR = join(process.env.APPDATA, "landc.xian.host");
const BAK = join(process.env.APPDATA, "landc.xian.host.verify-backup");
const PLUGIN_DATA = join(DIR, "plugin-data", "landc.note");
const PLUGIN_DB = join(PLUGIN_DATA, "notes", "landc_note.json");
const T1 = "窗口里的第一条";
const T2 = "窗口里的第二条";
const DECOY = "只写在别处的标题";

if (existsSync(DIR) && !existsSync(BAK)) renameSync(DIR, BAK);
else if (existsSync(DIR)) rmSync(DIR, { recursive: true, force: true });

function cli(db, args, input) {
  const r = spawnSync(NOTE_CLI, ["--json", "--db", db, ...args], {
    encoding: "buffer",
    input: input === undefined ? undefined : Buffer.from(input, "utf8"),
  });
  try {
    return JSON.parse(r.stdout.toString());
  } catch {
    return { ok: false, raw: r.stdout?.toString(), err: r.stderr?.toString() };
  }
}

let child = null;
let exited = false;
let exitInfo = null;
let stderrBuf = "";

const stopChild = async () => {
  if (!child || exited) return;
  // taskkill /T：WebView2 的浏览器进程是子进程，只 kill 父进程会留下一堆孤儿
  // （它们还占着 user-data-dir，下一次启动会拿旧状态）。
  spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], { stdio: "ignore" });
  const deadline = Date.now() + 5000;
  while (!exited && Date.now() < deadline) await sleep(100);
  if (!exited) {
    try {
      child.kill("SIGKILL");
    } catch {
      /* 已经没了 */
    }
    await sleep(500);
  }
};

const cleanup = async (code) => {
  await stopChild();
  if (!KEEP) {
    try {
      if (existsSync(DIR)) rmSync(DIR, { recursive: true, force: true });
      if (existsSync(BAK)) renameSync(BAK, DIR);
    } catch (e) {
      console.error(`还原数据目录失败：${e.message}`);
    }
  } else {
    console.log(`（--keep-data）数据留在 ${DIR}，备份在 ${BAK}`);
  }
  // 失败时把宿主自己的话说出来：`[manager] 授权后加载 … 失败` 这类行直接指认
  // 是「没触发加载」还是「加载本身错了」，比我在这边猜 DOM 为什么没变快得多。
  if (bad > 0) {
    const lines = stderrBuf.split(/\r?\n/).filter((l) => l.trim());
    console.log("\n宿主日志（末尾 30 行）：");
    for (const l of lines.slice(-30)) console.log(`  | ${l}`);
  }
  console.log();
  console.log("------------------------------");
  console.log(`通过 ${ok} 项，失败 ${bad} 项`);
  if (MUTATE) {
    // 变异模式下「绿」才是错：说明断言量不出这个错误。
    if (bad === 0) {
      console.log(`❌ 变异「${MUTATE}」没有被任何断言抓住 —— 这套断言在这条路上是空转的。`);
      process.exit(1);
    }
    console.log(`✅ 变异「${MUTATE}」被抓住（${bad} 条红）。断言有效。`);
    process.exit(0);
  }
  process.exit(code ?? (bad ? 1 : 0));
};

// ---------------------------------------------------------------------------
// CDP：极小的 Runtime.evaluate 客户端（与 LandcNote/tooling/desktop-verify.mjs 同源）
// ---------------------------------------------------------------------------
class Cdp {
  constructor(ws) {
    this.ws = ws;
    this.seq = 0;
    this.waiting = new Map();
    ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(ev.data);
      const w = this.waiting.get(msg.id);
      if (w) {
        this.waiting.delete(msg.id);
        msg.error ? w.reject(new Error(JSON.stringify(msg.error))) : w.resolve(msg.result);
      }
    });
  }

  static async attach(port, { timeoutMs = 30000, aborted = null, onProgress = null } = {}) {
    const deadline = Date.now() + timeoutMs;
    const beganAt = Date.now();
    let lastErr = "没有拿到 CDP 目标";
    let nextTick = 5000;
    const hosts = ["127.0.0.1", "[::1]"];
    while (Date.now() < deadline) {
      if (aborted?.()) throw new Error(`桌面宿主已退出（${aborted()}），CDP 无从连起`);
      for (const host of hosts) {
        try {
          const res = await fetch(`http://${host}:${port}/json/list`, {
            signal: AbortSignal.timeout(2000),
          });
          const list = await res.json();
          const page = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
          if (page) {
            const ws = new WebSocket(page.webSocketDebuggerUrl);
            await new Promise((res2, rej) => {
              ws.addEventListener("open", res2, { once: true });
              ws.addEventListener("error", () => rej(new Error("CDP WebSocket 连不上")), { once: true });
            });
            return new Cdp(ws);
          }
        } catch (e) {
          const why = e.cause?.code ?? (e.name === "TimeoutError" ? "请求超时" : e.message);
          lastErr = `${host}:${port} → ${why}`;
        }
      }
      const elapsed = Date.now() - beganAt;
      if (elapsed >= nextTick) {
        nextTick += 5000;
        onProgress?.(elapsed, lastErr);
      }
      await sleep(250);
    }
    throw new Error(`等 CDP 超时（${timeoutMs}ms）：${lastErr}`);
  }

  send(method, params = {}) {
    const id = ++this.seq;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
      setTimeout(() => {
        if (this.waiting.delete(id)) reject(new Error(`${method} 超时`));
      }, 15000);
    });
  }

  async eval(expression) {
    const r = await this.send("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: true,
    });
    if (r.exceptionDetails) {
      const d = r.exceptionDetails.exception?.description ?? r.exceptionDetails.text;
      throw new Error(`页面里报错：${d}`);
    }
    return r.result?.value;
  }

  /** 反复求值直到满足条件，返回最后一次的值（超时不抛）。 */
  async until(expression, okFn, timeoutMs = 8000) {
    const deadline = Date.now() + timeoutMs;
    let last;
    while (Date.now() < deadline) {
      last = await this.eval(expression);
      if (okFn(last)) return last;
      await sleep(200);
    }
    return last;
  }

  async text() {
    return this.eval("document.body.innerText");
  }

  /** 点文本精确匹配的按钮；返回是否点到了。 */
  async clickButton(label) {
    return this.eval(
      `(() => {
         const b = [...document.querySelectorAll('button')].find(x => x.textContent.trim() === ${JSON.stringify(label)});
         if (!b) return false;
         b.click();
         return true;
       })()`,
    );
  }

  /** 面板 iframe 里的正文（iframe 不存在时返回 null）。 */
  async panelText() {
    return this.eval(
      `(() => {
         const f = document.querySelector('iframe.panel-iframe');
         if (!f || !f.contentDocument) return null;
         const b = f.contentDocument.body;
         return b ? b.innerText : null;
       })()`,
    );
  }
}

async function boot() {
  exited = false;
  exitInfo = null;
  stderrBuf = "";
  // 三个 flag 是给**自动化**用的，不是给产品的：
  // - `--disable-*backgrounding*`：非交互会话里窗口没有前台可见性，Chromium 会把
  //   渲染进程挂起（表现为 CDP 连上、target 也在，但 Runtime.evaluate 永远不返回）。
  // - `--no-sandbox`：本机这个 agent 会话里 WebView2 的渲染进程**一起就崩**
  //   （`Target crashed` / `Render process gone`，不带它连 `1+1` 都求不出来）。
  //   加上才活着 —— 与 LandcNote 的 `desktop-verify.mjs --probe-no-sandbox` 是同一现象。
  //   它只降低这次验证的沙箱隔离，不改变被测代码；在正常交互终端上不加也能跑。
  const args = [
    `--remote-debugging-port=${PORT}`,
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--disable-background-timer-throttling",
    "--no-sandbox",
  ].join(" ");
  child = spawn(EXE, [], {
    env: { ...process.env, LANDCXIAN_BROWSER_ARGS: args },
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stdout.on("data", (b) => {
    stderrBuf += b.toString();
  });
  child.stderr.on("data", (b) => {
    stderrBuf += b.toString();
  });
  child.on("exit", (code, signal) => {
    exited = true;
    exitInfo = { code, signal };
  });
  return Cdp.attach(PORT, {
    timeoutMs: CDP_TIMEOUT,
    aborted: () => (exitInfo ? `退出码 ${exitInfo.code}，信号 ${exitInfo.signal}` : null),
    onProgress: (ms, err) => console.log(`  … 已等 ${(ms / 1000).toFixed(0)}s（${err}）`),
  });
}

// ---------------------------------------------------------------------------
// 开工
// ---------------------------------------------------------------------------
// 任何一步抛出来都要**带着宿主日志**收场：否则「evaluate 超时」这种症状
// 会被读成「脚本写错了」，而真因在宿主自己的 stderr 里（WebView2 建不出来、
// 渲染进程崩了，都是先出现一行 error 再静默）。
process.on("unhandledRejection", async (e) => {
  console.error(`\n未捕获的失败：${e?.stack ?? e}`);
  console.error(`宿主输出（前 1500 字）：\n${stderrBuf.slice(0, 1500) || "(empty)"}`);
  await cleanup(1);
});
process.on("uncaughtException", async (e) => {
  console.error(`\n未捕获的异常：${e?.stack ?? e}`);
  console.error(`宿主输出（前 1500 字）：\n${stderrBuf.slice(0, 1500) || "(empty)"}`);
  await cleanup(1);
});

console.log(`桌面宿主：${EXE}`);
console.log(`数据目录：${DIR}${existsSync(BAK) ? "（有既有数据，已备份）" : ""}`);

echo("== 1. 打包 + 真实安装器把插件装进 app_data ==");
// 包由插件自己的打包脚本产出（LandcNote/tooling/pack-plugin.sh，manifest 是
// rust/note-plugin/manifest.json）。**这里不现拼一份** —— 验证工具里拼的包与
// 真实发布的包会漂移，而漂移要到用户装不上那天才看得见。
const pack = spawnSync("bash", [NOTE_PACK, "--out", PLUGIN_ZIP], { encoding: "utf8", timeout: 300000 });
if (pack.status !== 0) {
  console.error(pack.stdout ?? "");
  console.error(pack.stderr ?? "");
  await cleanup(2);
}
truthy("打包脚本产出了插件包", existsSync(PLUGIN_ZIP));

const inst = spawnSync(INSTALL_PROBE, [PLUGIN_ZIP, DIR, "--keep"], {
  encoding: "utf8",
  timeout: 60000,
});
if (inst.status !== 0) {
  console.error(inst.stdout ?? "");
  console.error(inst.stderr ?? "");
  await cleanup(2);
}
truthy("安装器认这个包（install / load / invoke / 数据落位 / 面板落地 全成立）", inst.status === 0);

if (MUTATE === "broken-panel") {
  // 变异：把**已安装**的面板换成「不调 note.list、恒返回空列表」的版本。
  // 数据还在库里，但界面什么都不该画出来 —— 「画出第一条」必须红。
  // 改成装完之后替换（而不是换打包源），是因为包现在由插件自己的脚本产出，
  // 在验证脚本里改打包输入等于又造了一份「不是真包」的包。
  const installed = join(DIR, "plugins", "landc.note", "webui", "index.html");
  const original = readFileSyncText(installed);
  // 新界面把桥封进了 call(method, params)，所以替换的是 `call('note.list')`
  // 而不是旧的 `bridge.plugin.invoke('note.list', {})`。
  const mutated = original.replace(
    "call('note.list')",
    "Promise.resolve({ items: [] })",
  );
  if (mutated === original) {
    console.error("变异注入失败：已安装的 index.html 里找不到 call('note.list')（写法变了就改这里）");
    await cleanup(2);
  }
  writeFileSync(installed, mutated, "utf8");
  echo(`（变异 broken-panel）已安装的面板改成恒返回空列表：${installed}`);
}

// 夹具：**用 CLI 写进插件自己的库**，不是手搓 JSON —— 手写的结构一旦和 core 的
// 真实格式分叉，面板渲染失败会被误判成「渲染坏了」。
const a1 = MUTATE === "no-fixture"
  ? { ok: true, skipped: true }
  : cli(PLUGIN_DB, ["add", "--body", "@-", "--", T1], "第一条正文");
const a2 = MUTATE === "no-fixture"
  ? { ok: true, skipped: true }
  : cli(PLUGIN_DB, ["add", "--body", "@-", "--", T2], "第二条正文");
const stat = cli(PLUGIN_DB, ["stats"]);
if (MUTATE === "no-fixture") {
  // 变异：一条都不写，库是空的。面板会画「还没有笔记」—— 这时「画出第一条」必须红。
  echo(`（变异 no-fixture）库里 0 条：${stat.data?.documents}`);
} else {
  eq("夹具：CLI 往插件库里写了两条（docs = 2）", 2, stat.data?.documents);
}

// 负对照的数据：写到**另一个库**，面板里绝不该出现它。
const decoyDb = join(DIR, "plugin-data", "landc.note", "decoy.json");
const d1 = cli(decoyDb, ["add", "--body", "@-", "--", DECOY], "不该被看见");
truthy("负对照夹具写入成功（另一个库）", d1.ok === true);
truthy("两条真夹具都成功", a1.ok === true && a2.ok === true);

console.log("== 2. 建真窗口并连上 DevTools ==");
let cdp;
try {
  cdp = await boot();
} catch (e) {
  console.error(`连不上 DevTools：${e.message}`);
  console.error(`宿主输出（前 1200 字）：\n${stderrBuf.slice(0, 1200)}`);
  await cleanup(1);
}
pass("窗口建起来了，DevTools 端口可用");

const body = await cdp.until("document.body ? document.body.innerText : ''", (t) => t.length > 20, 15000);
truthy("主界面渲染出内容（不是白屏）", typeof body === "string" && body.length > 20);
truthy("侧栏与安装按钮在（宿主外壳自己画出来了）", /\bLandc XiAn\b/.test(body) && body.includes("从 zip 安装"));
await cdp.until("document.querySelectorAll('.plugin-card').length", (n) => n >= 1, 10000);
const cards = await cdp.eval(
  "[...document.querySelectorAll('.plugin-card')].map(c => c.innerText.replace(/\\s+/g,' ').trim())",
);
eq("列表页出现 1 张插件卡片", 1, cards?.length);
truthy("卡片是 LandcNote 且带 landc.note", (cards?.[0] ?? "").includes("LandcNote") && (cards?.[0] ?? "").includes("landc.note"));

// 点 tab 之前的基线：**还没有 iframe**。没有这条，「有 iframe」可能来自上一次渲染。
eq("此时底部还没有面板 iframe", null, await cdp.eval("document.querySelector('iframe.panel-iframe') ? 1 : null"));

console.log("== 3. 走用户的路：详情页同意权限 ==");
truthy("点到「详情」按钮", await cdp.clickButton("详情"));
const badgeNeeded = await cdp.until(
  "document.querySelector('.consent-badge') ? document.querySelector('.consent-badge').textContent.trim() : null",
  (t) => !!t,
  8000,
);
eq("未授权时详情页写明「需要确认」（闸门在 UI 上可见）", "需要确认", badgeNeeded);
truthy("点到「同意这些权限」", await cdp.clickButton("同意这些权限"));
const badgeNow = await cdp.until(
  "document.querySelector('.consent-badge') ? document.querySelector('.consent-badge').textContent.trim() : null",
  (t) => t === "已授权",
  10000,
);
eq("同意之后徽标变成「已授权」", "已授权", badgeNow);

console.log("== 4. 面板 dock：授权后自己出现，切 tab 后画出来 ==");
// 先分一次层：面板「后端有没有注册」和「前端有没有画」是两件事，混在一起看
// 「tab 没出现」会被当成渲染坏了。raw 是后端 ui_state 的 panels 部分。
const raw = await cdp.eval(
  `(async () => {
     const inv = window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke;
     if (!inv) return 'no-invoke';
     const s = await inv('host_shell_get_ui_state');
     return JSON.stringify(s && s.panels);
   })()`,
);
truthy("后端 ui_state 里已有可见面板（管理器的注册真的生效了）", /\{"panels":\[\{/.test(String(raw)));
// ui_state 由前端 1.5s 轮询一次，所以这里给足时间；同时它验的是「授权 → 加载 →
// 静态 UI 注册」这条链真的连通了，而不是等下一次启动。
const tabs = await cdp.until(
  "[...document.querySelectorAll('.panel-tab')].map(t => t.textContent.replace(/\\s+/g,'').trim())",
  (a) => Array.isArray(a) && a.some((t) => t && t.includes("笔记")),
  15000,
);
truthy("底部 dock 出现「笔记」面板 tab（授权后无需重启）", (tabs ?? []).some((t) => t.includes("笔记")));
if (!(tabs ?? []).some((t) => t.includes("笔记"))) {
  console.log(`      诊断 · 后端 panels = ${String(raw).slice(0, 400)}`);
  console.log(`      诊断 · DOM 里 .panel-dock = ${await cdp.eval("document.querySelector('.panel-dock') ? '有' : '无'")}`);
}
truthy("点到「笔记」tab", await cdp.eval(
  `(() => {
     const t = [...document.querySelectorAll('.panel-tab')].find(x => x.textContent.includes('笔记'));
     if (!t) return false;
     t.click();
     return true;
   })()`,
));

const pText = await cdp.until(
  `(() => {
     const f = document.querySelector('iframe.panel-iframe');
     if (!f || !f.contentDocument || !f.contentDocument.body) return null;
     return f.contentDocument.body.innerText;
   })()`,
  (t) => typeof t === "string" && t.includes("条"),
  15000,
);
truthy("面板 iframe 出现了（srcDoc + 桥注入成功）", typeof pText === "string");
if (typeof pText === "string") {
  truthy(`面板里画出第一条笔记「${T1}」`, pText.includes(T1));
  truthy(`面板里画出第二条笔记「${T2}」`, pText.includes(T2));
  truthy("面板计数写的是「2 条」", pText.includes("2 条"));
  truthy("面板里没有报错框（桥接与 note.list 都成功）", !pText.includes("宿主桥未注入") && !pText.includes("失败"));
  truthy(`负对照：只写在别处的「${DECOY}」没混进来`, !pText.includes(DECOY));
} else {
  fail("面板正文", "字符串", JSON.stringify(pText));
}

const bridge = await cdp.eval(
  `(() => {
     const f = document.querySelector('iframe.panel-iframe');
     if (!f || !f.contentWindow) return null;
     const h = f.contentWindow.host;
     return h && h.plugin && typeof h.plugin.invoke === 'function' ? 'plugin.invoke' : null;
   })()`,
);
eq("iframe 里 window.host.plugin.invoke 是可调用函数（桥真的进了 iframe 的上下文）", "plugin.invoke", bridge);

echo("== 5. 没有嵌入页的插件：必须说清楚，而不是给一个白页面 ==");
// LandcNote 的 `manifest.entry` 是二进制名（它只有面板，没有独立页面）。
// 在这之前点「嵌入打开」会去读那份 dll 当 HTML —— 界面白掉，用户分不清是
// 插件不支持还是宿主坏了。现在要求：拒绝，并指出该去哪。
truthy(
  "回到插件列表",
  await cdp.eval(
    `(() => {
       const n = [...document.querySelectorAll('.nav-item')].find(x => x.textContent.includes('插件管理'));
       if (!n) return false;
       n.click();
       return true;
     })()`,
  ),
);
truthy("点到「嵌入打开」", await cdp.clickButton("嵌入打开"));
const err = await cdp.until(
  "document.querySelector('.alert-error') ? document.querySelector('.alert-error').textContent : null",
  (t) => !!t,
  8000,
);
truthy("界面给出明确错误（不是静默白屏）", typeof err === "string" && err.length > 0);
if (typeof err === "string") {
  truthy("错误里说是「没有嵌入页」并带上 manifest.entry", err.includes("没有嵌入页") && err.includes("note_plugin.dll"));
  truthy("错误里指出去哪（面板型插件 → 底部「笔记」标签）", err.includes("面板型插件") && err.includes("笔记"));
}
eq(
  "没有进入嵌入视图（不是画了个空页）",
  null,
  await cdp.eval("document.querySelector('iframe.embed-iframe') ? 1 : null"),
);

echo("== 6. 收工 ==");
await cleanup();
