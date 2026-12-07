/** Serve the independently unpacked npm candidate and a generated consumer. */
import path from "node:path";

const root = process.argv[2];
if (!root) throw new Error("pass the fixture app directory");
const app = await Bun.build({
  entrypoints: [path.join(root, "browser.ts")],
  target: "browser",
  external: ["rcl-web"],
});
if (!app.success || !app.outputs[0]) throw new Error(app.logs.join("\n"));
const script = await app.outputs[0].text();
const html = `<!doctype html><title>External ROS interfaces smoke</title>
<script type="importmap">{"imports":{"rcl-web":"/package/dist/index.js"}}</script>
<p id="state" data-state="starting">Starting external ROS smoke</p><p id="value"></p><p id="count">0</p>
<script type="module" src="/app.js"></script>`;
Bun.serve({
  hostname: process.env.RCLWEB_CUSTOM_BIND ?? "127.0.0.1",
  port: 4174,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/") return new Response(html, { headers: { "Content-Type": "text/html" } });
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
