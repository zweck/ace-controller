// Opt-in live check, against an isolated ACE_HOME and a workspace with marker.txt.
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { setTimeout as pause } from "node:timers/promises";
const host = process.env.ACE_TEST_URL || "http://127.0.0.1:17071";
async function api(route, body, method = body ? "POST" : "GET") {
  const res = await fetch(host + "/api/" + route, {
    method,
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const data = await res.json();
  assert.ok(res.ok, JSON.stringify(data));
  return data;
}
const chat = await api("chats", { provider: "codex", completion_check: false, workspace_path: process.env.ACE_TEST_WORKSPACE });
const path = "chats/" + chat.id;
let claude = false;
for (const [provider, model, text] of [
  [
    "codex",
    null,
    "Read marker.txt in this folder. Reply with the file contents and the word violet. No other output.",
  ],
  [
    "claude_code",
    null,
    "What colour did the previous reply contain? Read marker.txt in this folder. Reply with that colour and the file contents.",
  ],
  [
    "open_code",
    "opencode/big-pickle",
    "Read marker.txt in this working directory. Which colour did the first agent mention? Reply with just that colour and the file contents.",
  ],
]) {
  await api(path, { provider, model }, "PATCH");
  const msg = await api(path + "/messages", { text, request_id: randomUUID(), provider, model });
  for (let i = 0; i < 180; i++) {
    const answer = (await api(path + "/messages")).at(-1);
    assert.equal(answer.id, msg.message_id);
    if (answer.status === "running") {
      await pause(1000);
      continue;
    }
    console.log(provider, answer.status, answer.error || answer.text.slice(-200));
    if (provider === "claude_code" && answer.status === "failed" && /login/.test(answer.error)) break;
    assert.equal(answer.status, "completed");
    assert.match(answer.text, /violet/i);
    assert.match(answer.text, /jade-73/);
    assert.equal(answer.provider, provider);
    if (provider === "claude_code") claude = true;
    break;
  }
}
const result = await api(path + "/messages");
assert.equal(result.length, 6);
assert.equal(result.at(-1).status, "completed");
assert.ok(claude, "Claude did not return a live reply");
