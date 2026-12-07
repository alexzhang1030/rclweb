/** Exercise the actual gateway UI in an installed Chromium/Chrome. */
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

const url = new URL(process.argv[2] ?? "http://127.0.0.1:4173/");
const customInterfaces = process.argv[3] === "--custom-interfaces";
const subscriptionResume = process.argv[3] === "--subscription-resume";
const expectSchemaRejection = process.argv[4] === "--expect-schema-rejection";
const expectDiscovery = process.argv[4] === "--expect-discovery";
const expectedValue = expectDiscovery ? "stock-sdk-discovered-topic"
  : expectSchemaRejection ? "schema-check-rejected"
  : subscriptionResume ? "subscription-resume"
  : customInterfaces ? "topic-service-action-cancel" : "jazzy-monitor-ready";
const minSamples = expectDiscovery ? 1 : expectSchemaRejection ? 0 : customInterfaces ? 4 : subscriptionResume ? 3 : 2;
if (!["127.0.0.1", "localhost"].includes(url.hostname)) {
  throw new Error("status-monitor smoke only accepts a loopback URL");
}

const browser = process.env.CHROMIUM_BIN ??
  Bun.which("google-chrome") ?? Bun.which("chromium") ?? Bun.which("chromium-browser");
if (!browser) throw new Error("Set CHROMIUM_BIN to your installed Chromium or Chrome executable");

const deadline = Date.now() + 45_000;
const budget = () => Math.max(1, deadline - Date.now());

async function waitFor<T>(check: () => Promise<T | undefined>, failure: string): Promise<T> {
  while (Date.now() < deadline) {
    const found = await check();
    if (found !== undefined) return found;
    await Bun.sleep(150);
  }
  throw new Error(failure);
}

await waitFor(async () => {
  try {
    const response = await fetch(url, { signal: AbortSignal.timeout(500) });
    return response.ok ? true : undefined;
  } catch {
    return undefined;
  }
}, "status-monitor did not start");

for (const [route, method] of [["/drain", "POST"], ["/metrics", "GET"]]) {
  const response = await fetch(new URL(route!, url), { method, signal: AbortSignal.timeout(budget()) });
  if (response.status !== 404) throw new Error("operation route unexpectedly exposed: " + route);
}

if (customInterfaces) {
  const row = process.env.RCLWEBD_SUPPORT_ROW ?? "J-FT";
  const dossier = new URL(url);
  dossier.port = "8794";
  dossier.pathname = "/configz";
  const config = await waitFor(async () => {
    try {
      const response = await fetch(dossier, { signal: AbortSignal.timeout(500) });
      if (!response.ok) return undefined;
      return await response.json() as {
        support_row_id: string;
        ros_distro: string;
        rmw_identifier: string;
      };
    } catch {
      return undefined;
    }
  }, "native gateway did not report its support row");
  const distro = row === "J-FT" ? "jazzy" : row === "H-FT" ? "humble" : undefined;
  if (!distro || config.support_row_id !== row || config.ros_distro !== distro
    || config.rmw_identifier !== "rmw_fastrtps_cpp") {
    throw new Error(`expected ${row}/Fast DDS, got ${JSON.stringify(config)}`);
  }
  console.log(`custom-interfaces: native gateway row ${row} (${distro}, ${config.rmw_identifier})`);
}

const profile = await mkdtemp(path.join(tmpdir(), "rclweb-status-chrome-"));
const flags = [
  "--headless", "--disable-dev-shm-usage", "--no-first-run", "--no-default-browser-check",
  "--disable-background-networking", "--remote-debugging-port=0", "--user-data-dir=" + profile,
];
if (process.env.RCLWEB_CHROME_NO_SANDBOX === "1") flags.push("--no-sandbox");
const child = Bun.spawn([browser, ...flags, "about:blank"], { stdout: "ignore", stderr: "pipe" });
let socket: WebSocket | undefined;

try {
  const devtools = await waitFor(async () => {
    if (child.exitCode !== null) {
      const details = await new Response(child.stderr).text();
      throw new Error("Chrome exited before DevTools started: " + details.trim());
    }
    try {
      const port = (await readFile(path.join(profile, "DevToolsActivePort"), "utf8")).split("\n")[0];
      const response = await fetch("http://127.0.0.1:" + port + "/json/list", {
        signal: AbortSignal.timeout(500),
      });
      const targets = await response.json() as { type: string; webSocketDebuggerUrl: string }[];
      return targets.find((target) => target.type === "page")?.webSocketDebuggerUrl;
    } catch {
      return undefined;
    }
  }, "Chrome did not start; check CHROMIUM_BIN and its sandbox");

  socket = new WebSocket(devtools);
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("DevTools connection timed out")), budget());
    socket!.addEventListener("open", () => { clearTimeout(timer); resolve(); }, { once: true });
    socket!.addEventListener("error", () => {
      clearTimeout(timer);
      reject(new Error("DevTools connection failed"));
    }, { once: true });
  });

  let id = 0;
  const diagnostics: string[] = [];
  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    const params = message.params;
    if (message.method === "Runtime.exceptionThrown") {
      const details = params?.exceptionDetails;
      diagnostics.push(details?.exception?.description ?? details?.text ?? "browser exception");
    } else if (message.method === "Network.responseReceived" && params?.response?.status >= 400) {
      diagnostics.push(params.response.status + " " + params.response.url);
    }
  });
  function cdp(method: string, params: object = {}): Promise<any> {
    const requestId = ++id;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        socket!.removeEventListener("message", message);
        reject(new Error(method + " timed out"));
      }, budget());
      function message(event: MessageEvent) {
        const response = JSON.parse(event.data);
        if (response.id !== requestId) return;
        clearTimeout(timer);
        socket!.removeEventListener("message", message);
        if (response.error) reject(new Error(response.error.message));
        else resolve(response.result);
      }
      socket!.addEventListener("message", message);
      socket!.send(JSON.stringify({ id: requestId, method, params }));
    });
  }
  await Promise.all([cdp("Runtime.enable"), cdp("Network.enable")]);
  await cdp("Page.navigate", { url: url.href });
  let last: unknown;
  const state = await waitFor(async () => {
    const evaluation = await cdp("Runtime.evaluate", {
      returnByValue: true,
      expression: "({ phase: document.querySelector('#state')?.dataset.state, " +
        "message: document.querySelector('#state')?.textContent, " +
        "value: document.querySelector('#value')?.textContent, " +
        "count: Number(document.querySelector('#count')?.textContent) })",
    });
    const sample = evaluation?.result?.value as
      { phase: string; message: string; value: string; count: number } | undefined;
    if (sample?.phase === "error") throw new Error(sample.message);
    last = sample;
    return sample?.phase === "receiving" && sample.value === expectedValue && sample.count >= minSamples
      ? sample
      : undefined;
  }, `browser did not produce ${expectedValue}`).catch((error) => {
    throw new Error(error.message + "; last page state: " + JSON.stringify(last) + "; browser: " + JSON.stringify(diagnostics.slice(-12)));
  });
  if (expectSchemaRejection && state.count !== 0) throw new Error("stale schema delivered a sample");
  console.log("status-monitor: actual browser rendered " + state.count + " samples: " + state.value);
} finally {
  socket?.close();
  child.kill();
  await child.exited;
  await rm(profile, { recursive: true, force: true });
}
