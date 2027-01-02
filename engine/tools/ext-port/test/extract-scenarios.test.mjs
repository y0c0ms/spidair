// The scrub of recorded sessions: what a tool call carries never reaches the committed file, whatever its keys are called.
import { test } from "node:test";
import assert from "node:assert/strict";
import { leftovers, mapSession, newStats } from "../extract-scenarios.mjs";

const message = (message) => ({ type: "message", message });
const PRIVATE = ["hunter2-prod-password", "/home/alice/clients/acme", "alice@example.com", "secret-1", "s3cr3t", "acme-key"];

/** A run whose tool call, result and text blocks hold private words under every kind of key. */
const session = () => [
  message({ role: "user", content: [{ type: "text", text: "s3cr3t" }] }),
  message({
    role: "assistant", stopReason: "toolUse", provider: "anthropic", model: "claude-haiku-4-5",
    content: [
      { type: "text", text: "s3cr3t", name: "secret-1" },
      { type: "toolCall", id: "toolu_1", name: "bash", arguments: {
        name: "hunter2-prod-password", source: "/home/alice/clients/acme", type: "s3cr3t", id: "acme-key", list: [{ role: "secret-1" }],
        env: { "alice@example.com owes 500": "v" } } },
    ],
  }),
  message({ role: "toolResult", toolName: "bash", toolCallId: "toolu_1", content: [{ type: "text", text: "s3cr3t", source: "secret-1", kind: "s3cr3t" }] }),
  message({ role: "assistant", stopReason: "stop", provider: "anthropic", model: "claude-haiku-4-5", content: "s3cr3t" }),
];

test("nothing of a tool call's arguments or a message's text passes, under any key", () => {
  const lines = mapSession(session(), newStats());
  const text = JSON.stringify(lines);
  for (const word of PRIVATE) assert.ok(!text.includes(word), `${word} in ${text}`);
  assert.equal(leftovers(lines).n, 0);
  // What the extensions branch on stays: the tool, its id as a hash, the block types, the model.
  const call = lines.find((l) => l.event === "tool_call").payload;
  assert.equal(call.toolName, "bash");
  assert.match(call.toolCallId, /^id-[0-9a-f]{12}$/);
  assert.deepEqual(Object.keys(call.input).slice(0, 5), ["name", "source", "type", "id", "list"]);
  const reply = lines.find((l) => l.event === "message_end" && l.payload.message.role === "assistant").payload.message;
  assert.deepEqual([reply.model, reply.stopReason], ["claude-haiku-4-5", "toolUse"]);
  assert.deepEqual(reply.content.map((b) => b.type), ["text", "toolCall"]);
  assert.equal(reply.content[1].name, "bash");
});

test("the self-check has a rule of its own: it finds what a wrong scrub lets through", () => {
  const found = (payload) => leftovers({ event: "tool_call", payload }).n;
  assert.equal(found({ toolName: "bash", toolCallId: "id-0123456789ab", input: { name: "xxxxxxxx", n: 5 } }), 0);
  assert.equal(found({ toolName: "bash", input: { name: "hunter2-prod-password" } }), 1);
  assert.equal(found({ toolName: "bash", input: { env: { "alice@example.com owes 500": "x" } } }), 1);
  assert.equal(found({ message: { role: "assistant", content: [{ type: "toolCall", name: "bash", arguments: { source: "secret-1" } }] } }), 1);
  assert.equal(found({ message: { role: "toolResult", content: [{ type: "text", kind: "secret-1" }] } }), 1);
  assert.equal(found({ message: { role: "assistant", content: [{ type: "text", name: "secret-1" }] } }), 1);
});
