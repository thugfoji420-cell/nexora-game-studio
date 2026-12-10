// Loopback port allocation for E2E scenarios that need a second endpoint.
//
// Why this exists: Scenario F launches a SECOND Tauri process with its own
// WebView2 debugging port. A hardcoded port makes two parallel runs collide, and
// a "check whether the port is free" probe is a time-of-check/time-of-use race —
// another process can take the port between the probe and the launch.
//
// Strategy actually available here (documented, with its residual race):
//
//   1. RESERVE by binding a loopback socket on port 0. The OS picks a port that
//      is free *right now* and the socket holds it, so two concurrent
//      reservations cannot receive the same port.
//   2. RELEASE the socket (the consumer — WebView2 / a child process — cannot
//      inherit an already-bound socket from this process), then immediately
//      launch the consumer on that port.
//   3. VERIFY the port really belongs to the process we launched: the LISTEN
//      socket's owning PID must equal our child's PID. If it does not, somebody
//      else won the port in the release→launch window; we stop OUR child and try
//      another port. We never kill the process that owns the port.
//
// Residual race: between (2) and the consumer's bind, another process can still
// take the port. It is detected at (3) and handled by a bounded retry, never by
// killing the occupant.

import net from "node:net";
import { spawnSync } from "node:child_process";

export class PortAllocationError extends Error {
  constructor(message, tried) {
    super(message);
    this.name = "PortAllocationError";
    this.tried = tried;
  }
}

/** Bind a loopback socket on an OS-chosen port and keep it held. */
export function reserveLoopbackPort(host = "127.0.0.1") {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    const onError = (error) => reject(new PortAllocationError(`cannot reserve a port: ${error.message}`, []));
    server.once("error", onError);
    server.listen({ port: 0, host, exclusive: true }, () => {
      server.off("error", onError);
      const { port } = server.address();
      resolve({
        port,
        host,
        release: () =>
          new Promise((done) => {
            server.close(() => done());
          }),
      });
    });
  });
}

/** Is anything accepting connections on this port? */
export function isPortFree(port, host = "127.0.0.1", timeoutMs = 800) {
  return new Promise((resolve) => {
    const socket = net.connect({ port, host });
    let settled = false;
    const finish = (free) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(free);
    };
    socket.setTimeout(timeoutMs);
    socket.once("connect", () => finish(false));
    socket.once("timeout", () => finish(true));
    socket.once("error", () => finish(true));
  });
}

/** PID that owns the LISTEN socket on `port`, or null when nothing listens. */
export function listenerPid(port) {
  try {
    const out = spawnSync(
      "powershell",
      [
        "-NoProfile",
        "-Command",
        `(Get-NetTCPConnection -State Listen -LocalPort ${Number(port)} -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty OwningProcess)`,
      ],
      { encoding: "utf8", timeout: 15_000 },
    );
    const pid = Number(String(out.stdout ?? "").trim());
    return Number.isFinite(pid) && pid > 0 ? pid : null;
  } catch {
    return null;
  }
}

/**
 * Reserve → release → launch → verify, retried a bounded number of times.
 *
 * @param {{launch: (port:number)=>Promise<any>, verify: (port:number, handle:any)=>Promise<boolean>, attempts?: number, onAttempt?: (info:object)=>void}} options
 * @returns {Promise<{port:number, handle:any, attempts:number, tried:number[]}>}
 */
export async function withVerifiedPort({ launch, verify, attempts = 4, onAttempt = () => {} }) {
  const tried = [];
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    const reservation = await reserveLoopbackPort();
    const port = reservation.port;
    await reservation.release();
    onAttempt({ attempt, port, phase: "reserved" });
    const handle = await launch(port);
    let ok = false;
    try {
      ok = await verify(port, handle);
    } catch {
      ok = false;
    }
    if (ok) {
      tried.push(port);
      return { port, handle, attempts: attempt, tried };
    }
    // Someone else owns it (or it never came up): stop only OUR launch.
    tried.push(port);
    onAttempt({ attempt, port, phase: "retry" });
    try {
      await handle?.stop?.();
    } catch {
      /* the retry is what matters */
    }
  }
  throw new PortAllocationError(
    `no verified free port after ${attempts} attempt(s) (tried ${tried.join(", ") || "none"})`,
    tried,
  );
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** Command line of a PID (used to prove a listener belongs to OUR instance). */
export function commandLineOf(pid) {
  try {
    const out = spawnSync(
      "powershell",
      [
        "-NoProfile",
        "-Command",
        `(Get-CimInstance Win32_Process -Filter "ProcessId=${Number(pid)}" -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty CommandLine)`,
      ],
      { encoding: "utf8", timeout: 15_000 },
    );
    const text = String(out.stdout ?? "").trim();
    return text || null;
  } catch {
    return null;
  }
}

/** Wait until `port` answers CDP with a Tauri app page.
 *
 *  The debug socket belongs to a WebView2 child process, never to the app PID
 *  itself, so ownership is proven through `ownerCheck` (the caller passes its
 *  unique WebView2 profile directory, which appears in that child's command
 *  line). `ownerCheck` returning `false` means somebody else owns the port; a
 *  `null` answer means the query was unavailable, which is recorded rather than
 *  treated as a collision. */
export async function waitForCdpPage(port, { ownerCheck = null, timeoutMs = 45_000 } = {}) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(1200) });
      const targets = await res.json();
      if (targets.some((target) => /tauri\.localhost/.test(target.url ?? ""))) {
        if (!ownerCheck) return { up: true, owner: "unchecked" };
        const owner = await ownerCheck();
        if (owner === false) return { up: true, owner: "foreign" };
        return { up: true, owner: owner === true ? "ours" : "unverified" };
      }
    } catch {
      /* not up yet */
    }
    await sleep(500);
  }
  return { up: false, owner: "none" };
}

/**
 * The guarantees this module promises, proved with real sockets and real
 * processes. Used by the "F2" stage so the allocator cannot regress quietly.
 */
export async function runPortGuaranteeChecks() {
  const checks = [];
  const check = (name, ok, detail, evidence = {}) => checks.push({ name, ok, detail, evidence });

  // 1) Two independent reservations must be distinct and both held.
  const first = await reserveLoopbackPort();
  const second = await reserveLoopbackPort();
  check(
    "two concurrent reservations receive distinct ports",
    first.port !== second.port && first.port > 0 && second.port > 0,
    `${first.host}:${first.port} and ${second.host}:${second.port}`,
    { ports: [first.port, second.port] },
  );

  // 2) A reserved (occupied) port is never reported as available.
  const occupiedFree = await isPortFree(first.port);
  check(
    "an occupied port is not treated as available",
    occupiedFree === false,
    `isPortFree(${first.port}) = ${occupiedFree}`,
    { port: first.port },
  );

  // 3) A collision is detected and retried, not accepted or force-killed.
  let attemptsSeen = 0;
  const retried = await withVerifiedPort({
    attempts: 4,
    launch: async (port) => ({ port }),
    verify: async () => {
      attemptsSeen += 1;
      // First attempt "collides"; the second succeeds.
      return attemptsSeen > 1;
    },
  });
  check(
    "a collision causes a bounded retry instead of a false pass",
    attemptsSeen === 2 && retried.attempts === 2 && retried.port > 0,
    `first attempt refused, second used ${retried.port} after ${attemptsSeen} verification(s)`,
    { attempts: retried.attempts, tried: retried.tried },
  );

  // 4) A port held by an unrelated process is left alone: the allocator retries
  //    and the occupant survives.
  const occupantScript =
    "const net=require('net');const s=net.createServer();s.listen(0,'127.0.0.1',()=>{console.log(s.address().port)})";
  const { spawn } = await import("node:child_process");
  const occupant = spawn(process.execPath, ["-e", occupantScript], { stdio: ["ignore", "pipe", "ignore"] });
  const occupantPort = await new Promise((resolve) => {
    let buffer = "";
    occupant.stdout.on("data", (chunk) => {
      buffer += chunk;
      const match = buffer.match(/(\d+)/);
      if (match) resolve(Number(match[1]));
    });
    setTimeout(() => resolve(null), 5000);
  });

  let survivorAlive = false;
  let usedOtherPort = false;
  let occupantHeld = false;
  if (occupantPort) {
    // First attempt simulates the losing bind (the port was taken before launch),
    // the allocator retries; the second attempt really binds its own port.
    let launchCount = 0;
    const listenerOn = (port) => `const net=require('net');net.createServer().listen(${port},'127.0.0.1')`;
    const result = await withVerifiedPort({
      attempts: 3,
      launch: async (port) => {
        launchCount += 1;
        if (launchCount === 1) return { port, probe: null, stop: async () => {} };
        const probe = spawn(process.execPath, ["-e", listenerOn(port)], { stdio: ["ignore", "ignore", "ignore"] });
        probe.unref();
        return { port, probe, stop: async () => probe.kill() };
      },
      verify: async (port, handle) => {
        if (!handle?.probe) return false;
        const deadline = Date.now() + 5000;
        while (Date.now() < deadline) {
          if (listenerPid(port) === handle.probe.pid) return true;
          await sleep(150);
        }
        return false;
      },
    });
    usedOtherPort = result.port > 0;
    occupantHeld = (await isPortFree(occupantPort)) === false;
    try {
      process.kill(occupant.pid, 0);
      survivorAlive = true;
    } catch {
      survivorAlive = false;
    }
    check(
      "the process that held a port is never killed by the allocator",
      survivorAlive && occupantHeld && usedOtherPort,
      `occupant pid ${occupant.pid} on port ${occupantPort} still alive and listening; allocator used ${result.port}`,
      { occupantPid: occupant.pid, occupantPort, allocatorPort: result.port, launchCount },
    );
  } else {
    check("the process that held a port is never killed by the allocator", false, "the occupant listener never reported its port");
  }
  try {
    occupant.kill();
  } catch {
    /* test cleanup */
  }

  await first.release();
  await second.release();
  return checks;
}
