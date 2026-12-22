// `npm run tauri …`: the Tauri CLI, except that `dev` first finds a free
// port for Vite (1420, or the next free one) and points the app at it, so a
// second checkout or a stray server on 1420 doesn't stop it.
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";

const FIRST_PORT = 1420;
const TRIES = 50;

/** Whether nothing listens on `port` at `host` (Vite's "localhost" may be either). */
function freeOn(port, host) {
  return new Promise((resolve) => {
    const server = net.createServer();
    server.once("error", (error) => resolve(error.code === "EADDRNOTAVAIL" || error.code === "EAFNOSUPPORT"));
    server.listen({ port, host, exclusive: true }, () => server.close(() => resolve(true)));
  });
}

async function freePort() {
  for (let port = FIRST_PORT; port < FIRST_PORT + TRIES; port++) {
    if ((await freeOn(port, "127.0.0.1")) && (await freeOn(port, "::1"))) return port;
  }
  throw new Error(`No free port from ${FIRST_PORT} to ${FIRST_PORT + TRIES - 1}`);
}

const args = process.argv.slice(2);
const env = { ...process.env };
if (args[0] === "dev") {
  const port = await freePort();
  if (port !== FIRST_PORT) console.log(`Port ${FIRST_PORT} is in use; using ${port}`);
  env.VITE_PORT = String(port);
  const config = join(mkdtempSync(join(tmpdir(), "attune-dev-")), "tauri.dev.json");
  // The content security policy allows the dev server's live reload only
  // on its usual port.
  const base = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  const devCsp = base.app?.security?.devCsp?.replaceAll(`localhost:${FIRST_PORT}`, `localhost:${port}`);
  const override = { build: { devUrl: `http://localhost:${port}` } };
  if (devCsp) override.app = { security: { devCsp } };
  writeFileSync(config, JSON.stringify(override));
  args.push("--config", config);
}

const cli = createRequire(import.meta.url).resolve("@tauri-apps/cli/tauri.js");
const child = spawn(process.execPath, [cli, ...args], { stdio: "inherit", env });
child.on("exit", (code, signal) => process.exit(signal ? 1 : (code ?? 0)));
