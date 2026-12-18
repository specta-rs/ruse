// Benchmarks static file serving: for each mode and scenario, starts a fresh
// server under `/usr/bin/time -l`, loads it with `oha`, and reports requests
// per second, throughput, and the server's peak RSS above its idle RSS.
//
// Usage: node run.mjs [--duration 8s] [--modes embedded,disk] [--only 1k,64m] [--out results.json]
import { spawn, execFileSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const arg = (name, fallback) => {
  const i = process.argv.indexOf(`--${name}`);
  return i < 0 ? fallback : process.argv[i + 1];
};
const duration = arg("duration", "8s");
const modes = arg("modes", "embedded,disk").split(",");
const only = arg("only", "")?.split(",").filter(Boolean);
const out = arg("out", "");
const base = new URL(".", import.meta.url).pathname;

const scenarios = [
  { name: "1k", path: "/assets/1k.bin", c: 64 },
  { name: "16k", path: "/assets/16k.bin", c: 64 },
  { name: "256k", path: "/assets/256k.bin", c: 64 },
  { name: "4m", path: "/assets/4m.bin", c: 32 },
  { name: "64m", path: "/assets/64m.bin", c: 16 },
  { name: "spa", path: "/settings/profile", c: 64 },
  { name: "304", path: "/assets/1k.bin", c: 64, revalidate: true },
].filter((s) => !only?.length || only.includes(s.name));

execFileSync("cargo", ["build", "--release", "--quiet"], { cwd: base, stdio: "inherit" });
const bin = join(base, "target/release/static-bench");
const dir = mkdtempSync(join(tmpdir(), "static-bench-"));
execFileSync(bin, ["prepare", "0", dir]);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let port = 41000 + Math.floor(Math.random() * 1000);

async function ready(url) {
  for (let i = 0; i < 200; i++) {
    try {
      const res = await fetch(url, { method: "HEAD" });
      return res.headers.get("etag");
    } catch {
      await sleep(50);
    }
  }
  throw new Error("server did not start");
}

const rss = (pid) => Number(execFileSync("ps", ["-o", "rss=", "-p", String(pid)]).toString().trim()) * 1024;

const results = [];
for (const mode of modes) {
  for (const s of scenarios) {
    port += 1;
    const time = spawn("/usr/bin/time", ["-l", bin, mode, String(port), dir], { stdio: ["ignore", "ignore", "pipe"] });
    let stderr = "";
    time.stderr.on("data", (d) => (stderr += d));
    const url = `http://127.0.0.1:${port}${s.path}`;
    const etag = mode === "ceiling" ? "x" : await ready(url);
    if (mode === "ceiling") await ready(url);
    const pid = Number(execFileSync("pgrep", ["-P", String(time.pid)]).toString().trim());
    await sleep(200);
    const idle = rss(pid);
    const headers = s.revalidate ? ["-H", `If-None-Match: ${etag}`] : [];
    const raw = execFileSync("oha", ["-z", duration, "-c", String(s.c), "--no-tui", "--output-format", "json", ...headers, url], {
      maxBuffer: 1 << 26,
    }).toString();
    const report = JSON.parse(raw);
    process.kill(pid, "SIGTERM");
    await new Promise((r) => time.on("exit", r));
    const peak = Number(/(\d+)\s+maximum resident set size/.exec(stderr)?.[1] ?? 0);
    const statuses = report.statusCodeDistribution ?? {};
    const cpu = /([\d.]+)\s+real\s+([\d.]+)\s+user\s+([\d.]+)\s+sys/.exec(stderr);
    const requests = Object.values(statuses).reduce((a, b) => a + b, 0);
    const cpuUs = cpu && requests ? +(((+cpu[2] + +cpu[3]) * 1e6) / requests).toFixed(1) : null;
    const row = {
      mode,
      scenario: s.name,
      rps: Math.round(report.summary.requestsPerSec),
      mibPerSec: Math.round((report.summary.sizePerSec ?? 0) / 1048576),
      cpuUsPerReq: cpuUs,
      p99ms: +((report.latencyPercentiles?.p99 ?? 0) * 1000).toFixed(2),
      peakRssMiB: +(peak / 1048576).toFixed(1),
      idleRssMiB: +(idle / 1048576).toFixed(1),
      overheadMiB: +((peak - idle) / 1048576).toFixed(1),
      statuses,
    };
    results.push(row);
    console.log(JSON.stringify(row));
  }
}
console.table(results.map(({ statuses, ...r }) => r));
if (out) writeFileSync(out, JSON.stringify(results, null, 2));