// Minimal Node server entry for Nexora's Node-side services.
//
// Lifecycle contract (see server/tracing.ts):
//  - STARTUP: initRespanTracing() runs first — before anything could create
//    an LLM client. With no RESPAN_API_KEY it is a no-op and the process
//    behaves exactly as before (dev and CI need no key).
//  - SHUTDOWN: SIGINT/SIGTERM close the HTTP server, then flush pending
//    spans and shut the tracer down so none are dropped.
//
// Run: npm run server  (node server/index.ts — Node 22.18+ runs TS natively)

import http from "node:http";
import {
  flushRespanTracing,
  initRespanTracing,
  shutdownRespanTracing,
} from "./tracing.ts";

const HOST = "127.0.0.1";
// PORT must be a positive integer; empty/zero/garbage (hosts often export
// PORT=0) falls back to the default instead of binding a random port.
const REQUESTED_PORT = Number(process.env.PORT);
const PORT = Number.isInteger(REQUESTED_PORT) && REQUESTED_PORT > 0 ? REQUESTED_PORT : 4300;

async function main(): Promise<void> {
  // 1. Tracing first — before any LLM client can exist. A key that is set
  // but fails to initialize is a deliberate misconfiguration: fail fast at
  // startup rather than run untraced while the operator believes spans flow.
  const tracer = await initRespanTracing();
  console.log(
    tracer
      ? `respan tracing: ON (RESPAN_BASE_URL=${process.env.RESPAN_BASE_URL ?? "default collector"})`
      : "respan tracing: off (RESPAN_API_KEY not set)",
  );

  // 2. HTTP surface — minimal for now; future Node-side LLM routes go here.
  const server = http.createServer((req, res) => {
    if (req.url === "/healthz") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ ok: true, tracing: tracer !== null }));
      return;
    }
    res.writeHead(404, { "content-type": "text/plain" });
    res.end("not found\n");
  });

  // 3. Shutdown path — run once no matter how many signals arrive.
  let shuttingDown = false;
  const shutdown = async (signal: string): Promise<void> => {
    if (shuttingDown) {
      return;
    }
    shuttingDown = true;
    console.log(`${signal} received — shutting down`);
    const closed = new Promise<void>((resolve) => server.close(() => resolve()));
    server.closeAllConnections();
    await closed;
    await flushRespanTracing(); // don't drop pending spans
    await shutdownRespanTracing(); // deactivate plugins + stop the OTEL pipeline
    process.exit(0);
  };
  process.on("SIGINT", () => void shutdown("SIGINT"));
  process.on("SIGTERM", () => void shutdown("SIGTERM"));

  server.on("error", (err) => {
    console.error(`server failed to listen on ${HOST}:${PORT}: ${err.message}`);
    process.exit(1);
  });

  server.listen(PORT, HOST, () => {
    console.log(`nexora node server listening on http://${HOST}:${PORT}`);
  });
}

main().catch((err) => {
  console.error("server startup failed:", err);
  process.exit(1);
});
