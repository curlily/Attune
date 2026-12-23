// Checks the Worker's own part of the relay: sockets, closing, timers and
// limits. The session logic is tested in server/tests/e2e.rs. Start it with
// short settings first, from worker/:
//
//     npx wrangler@4 dev --var ATTUNE_RECONNECT_GRACE_SECS:1 --var ATTUNE_JOIN_ATTEMPTS_PER_MINUTE:3
//     node --test test.mjs

import assert from "node:assert/strict";
import { test } from "node:test";

const url = process.env.RELAY_URL ?? "ws://127.0.0.1:8787/ws";
const PROTOCOL_VERSION = 2;

function within(promise, what, ms = 5_000) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`timed out: ${what}`)), ms);
  });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

class Client {
  #received = [];
  #waiting = [];

  static async connect() {
    const client = new Client();
    client.socket = new WebSocket(url);
    client.closed = new Promise((resolve) => {
      client.socket.onclose = (event) => resolve(event.code);
    });
    client.socket.onmessage = ({ data }) => {
      client.#received.push(JSON.parse(data));
      client.#waiting.splice(0).forEach((wake) => wake());
    };
    await within(
      new Promise((resolve, reject) => {
        client.socket.onopen = resolve;
        client.socket.onerror = () => reject(new Error("could not connect"));
      }),
      "connect",
    );
    return client;
  }

  send(message) {
    this.socket.send(typeof message === "string" ? message : JSON.stringify(message));
  }

  /** The next message of `type` (skipping others) that `matches`. */
  next(type, matches = () => true) {
    const find = async () => {
      for (;;) {
        while (this.#received.length) {
          const message = this.#received.shift();
          if (message.type === type && matches(message)) return message;
        }
        await new Promise((wake) => this.#waiting.push(wake));
      }
    };
    return within(find(), type);
  }
}

const hello = (clientId) => ({
  protocolVersion: PROTOCOL_VERSION,
  clientId,
  displayName: clientId,
});

async function create(clientId = "a") {
  const client = await Client.connect();
  client.send({
    type: "session.create",
    ...hello(clientId),
    initialState: {
      queue: [],
      currentEntryId: null,
      playback: { isPlaying: false, positionMs: 0, positionCapturedAtMs: 0 },
      repeat: "off",
    },
  });
  return { client, created: await client.next("session.created") };
}

async function join(sessionId, clientId, rejoinSecret) {
  const client = await Client.connect();
  client.send({ type: "session.join", ...hello(clientId), sessionId, rejoinSecret });
  return client;
}

test("plain requests", async () => {
  const http = url.replace(/^ws/, "http");
  const health = await fetch(new URL("/healthz", http));
  assert.equal(await health.text(), "ok");
  assert.equal((await fetch(http)).status, 426);
  assert.equal((await fetch(new URL("/other", http))).status, 404);
});

test("a refused first message is answered, then closed", async () => {
  const client = await Client.connect();
  client.send({ type: "session.leave" });
  assert.equal((await client.next("session.error")).code, "notJoined");
  await within(client.closed, "close");
});

test("leaving closes the socket and ends the session", async () => {
  const { client, created } = await create();
  const other = await join(created.sessionId, "b");
  await other.next("session.joined");
  other.send({ type: "session.leave" });
  await other.next("session.left");
  await within(other.closed, "close after leaving");
  await client.next("session.participants", (m) => m.participants.length === 1);
  client.send({ type: "session.leave" });
  await within(client.closed, "close after leaving");
});

test("removing someone closes their socket and keeps them out", async () => {
  const { client, created } = await create();
  const other = await join(created.sessionId, "b");
  await other.next("session.joined");
  client.send({ type: "participant.remove", clientId: "b" });
  // This client didn't list the "removal" feature, so it's told as if it left.
  await other.next("session.left");
  await within(other.closed, "close after being removed");
  await client.next("session.participants", (m) => m.participants.length === 1);
  const again = await Client.connect();
  again.send({
    type: "session.join",
    ...hello("b"),
    features: ["removal"],
    sessionId: created.sessionId,
  });
  assert.equal((await again.next("session.error")).code, "removed");
  await within(again.closed, "close");
  client.send({ type: "session.leave" });
});

test("unparsable text and binary don't end the connection", async () => {
  const { client } = await create();
  client.socket.send(new Uint8Array([1, 2, 3]));
  client.send("{garbage");
  assert.equal((await client.next("session.error")).code, "invalidMessage");
  client.send({ type: "session.snapshot.request", requestId: "r1" });
  await client.next("session.snapshot");
  client.send({ type: "session.leave" });
});

test("a message over 1 MiB closes the connection", async () => {
  const { client } = await create();
  client.send(" ".repeat(1024 * 1024 + 1));
  assert.equal(await within(client.closed, "close"), 1009);
});

test("a rejoin takes the seat over from the old connection", async () => {
  const { client, created } = await create();
  const other = await join(created.sessionId, "a", created.rejoinSecret);
  await other.next("session.joined");
  await within(client.closed, "the old connection closes");
  other.send({ type: "session.snapshot.request", requestId: "r1" });
  await other.next("session.snapshot");
  other.send({ type: "session.leave" });
});

test("a lost connection keeps its seat for the grace period only", async () => {
  const { client, created } = await create();
  const other = await join(created.sessionId, "b");
  await other.next("session.joined");
  other.socket.close();
  await client.next("session.participants", (m) => m.participants.some((p) => !p.connected));
  await client.next("session.participants", (m) => m.participants.length === 1);
  client.send({ type: "session.leave" });
});

test("a flood is cut off, and the others stay", async () => {
  const { client, created } = await create();
  const flood = await join(created.sessionId, "flood");
  await flood.next("session.joined");
  for (let i = 0; i < 400; i++) flood.send("{}");
  await flood.next("session.error", (m) => m.code === "rateLimited");
  await within(flood.closed, "close");
  client.send({ type: "session.snapshot.request", requestId: "r1" });
  await client.next("session.snapshot");
  client.send({ type: "session.leave" });
});

// Last: it uses up this address's join attempts.
test("guessing codes is limited", async () => {
  const codes = [];
  for (let i = 0; i < 4; i++) {
    const client = await join("AAAA", "guess");
    codes.push((await client.next("session.error")).code);
    await within(client.closed, "close");
  }
  assert.deepEqual(codes, [
    "invalidCredentials",
    "invalidCredentials",
    "invalidCredentials",
    "rateLimited",
  ]);
});
