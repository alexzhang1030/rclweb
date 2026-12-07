/** Serve the independently unpacked npm candidate and a generated consumer. */
import path from "node:path";

const root = process.argv[2];
if (!root) throw new Error("pass the fixture app directory");
async function bundle(entry: string): Promise<string> {
  const app = await Bun.build({ entrypoints: [entry], target: "browser", external: ["rcl-web"] });
  if (!app.success || !app.outputs[0]) throw new Error(app.logs.join("\n"));
  return app.outputs[0].text();
}
const script = await bundle(path.join(root, "browser.ts"));
const staleEntry = path.join(root, "stale", "browser.ts");
const staleScript = await Bun.file(staleEntry).exists() ? await bundle(staleEntry) : null;
const discoveryEntry = path.join(root, "browser-discover.ts");
const discoveryScript = await Bun.file(discoveryEntry).exists() ? await bundle(discoveryEntry) : null;
function page(scriptPath: string): Response {
  const html = `<!doctype html><title>External ROS interfaces smoke</title>
<script type="importmap">{"imports":{"rcl-web":"/package/dist/index.js"}}</script>
<p id="state" data-state="starting">Starting external ROS smoke</p><p id="value"></p><p id="count">0</p>
<script type="module" src="${scriptPath}"></script>`;
  return new Response(html, { headers: { "Content-Type": "text/html" } });
}
Bun.serve({
  hostname: process.env.RCLWEB_CUSTOM_BIND ?? "127.0.0.1",
  port: 4174,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/") return page("/app.js");
    if (discoveryScript !== null && url.pathname === "/discover/") return page("/discover/app.js");
    if (discoveryScript !== null && url.pathname === "/discover/app.js") {
      return new Response(discoveryScript, { headers: { "Content-Type": "text/javascript" } });
    }
    if (staleScript !== null && url.pathname === "/stale/") return page("/stale/app.js");
    if (staleScript !== null && url.pathname === "/stale/app.js") {
      return new Response(staleScript, { headers: { "Content-Type": "text/javascript" } });
    }
    if (url.pathname === "/app.js") return new Response(script, { headers: { "Content-Type": "text/javascript" } });
    if (!/^\/package\/(dist\/([A-Za-z0-9_.-]+\/)*[A-Za-z0-9_-]+\.js|wasm\/rclweb\.wasm)$/.test(url.pathname)) {
      return new Response("not found", { status: 404 });
    }
    const file = Bun.file(path.join(root, url.pathname.slice(1)));
    if (!await file.exists()) return new Response("not found", { status: 404 });
    return new Response(file, { headers: { "Content-Type": url.pathname.endsWith(".wasm") ? "application/wasm" : "text/javascript" } });
  },
});
console.log("external ROS browser app ready on port 4174");
