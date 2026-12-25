#!/usr/bin/env python3
"""Writes the synthetic Pi session `replay-session.jsonl` for tests/replay.rs (no real session content).

Three compactions: k1 drops 25 older standing instructions, 3 newer ones, an ask/answer pair, a todo list, file
reads and edits, lookups and a bash call whose `command` is not a string; its recorded summary is model-written
markdown (Goal / Constraints / ...), so k2 measures foreign-summary carry; k3 checks the constraint lines one
compaction later. After k2 the agent re-reads files and repeats lookups from before the cut.

Run from this directory: python3 make_session.py
"""
import json

SYL = ["zor", "bla", "kef", "mun", "tri", "vax", "pel", "quo", "dri", "sna", "gub", "yel", "fov", "wix", "rha"]
TEMPLATES = [
    "Always run the {a} formatter before touching {b} files and keep the {c} log.",
    "Never push {a} branches without the {b} review and the {c} checklist.",
    "You must keep {a} tokens out of {b} commits and the {c} archive.",
    "Prefer the {a} client over {b} wrappers when calling the {c} endpoint.",
    "Don't rename {a} modules while the {b} migration feeds the {c} queue.",
    "From now on, only use {a} fixtures for {b} tests in the {c} suite.",
    "Make sure every {a} handler logs {b} context before the {c} retry.",
]


def word(i, k):
    j = i * 3 + k
    return SYL[j % len(SYL)] + SYL[j // len(SYL)] + SYL[j * 7 % len(SYL)] + "ix"


def instruction(i):
    return TEMPLATES[i % len(TEMPLATES)].format(a=word(i, 0), b=word(i, 1), c=word(i, 2))


class Session:
    def __init__(self):
        self.lines = [{"type": "session", "version": 3, "id": "fixture", "timestamp": "2026-11-28T00:00:00.000Z",
                       "cwd": "/work/demo"}]
        self.last = None
        self.calls = 0

    def entry(self, typ, **fields):
        eid = f"e{len(self.lines)}"
        self.lines.append({"type": typ, "id": eid, "parentId": self.last,
                           "timestamp": "2026-11-28T00:00:00.000Z", **fields})
        self.last = eid
        return eid

    def user(self, text):
        return self.entry("message", message={"role": "user", "content": [{"type": "text", "text": text}],
                                              "timestamp": len(self.lines)})

    def said(self, text, calls=()):
        content = [{"type": "text", "text": text}] if text else []
        content += [{"type": "toolCall", "id": cid, "name": name, "arguments": args} for cid, name, args in calls]
        usage = {"input": 10, "output": 10, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 20}
        return self.entry("message", message={
            "role": "assistant", "content": content, "api": "anthropic-messages", "provider": "anthropic",
            "model": "fixture", "usage": usage, "stopReason": "toolUse" if calls else "stop",
            "timestamp": len(self.lines)})

    def tool(self, name, args, output, error=False):
        self.calls += 1
        cid = f"c{self.calls}"
        self.said("", [(cid, name, args)])
        self.entry("message", message={"role": "toolResult", "toolCallId": cid, "toolName": name,
                                       "content": [{"type": "text", "text": output}], "isError": error,
                                       "timestamp": len(self.lines)})

    def read(self, path, lines=40):
        body = "\n".join(f"{n}: line {n} of {path}" for n in range(1, lines + 1))
        self.tool("read", {"path": path}, body)

    def bash(self, command, output):
        self.tool("bash", {"command": command}, output)

    def compaction(self, first_kept, summary):
        return self.entry("compaction", summary=summary, firstKeptEntryId=first_kept, tokensBefore=60000)


FOREIGN = """## Goal
Ship the demo service with a cache layer.

## Constraints & Preferences
- Keep the cache expiry at three hundred seconds for every tenant.
- The staging cluster stays frozen until the vendor audit closes.

## Progress
### Done
- Cache layer wired into the request path.
### In Progress
- Database pool tuning.

## Key Decisions
- Redis backs the cache because the team already runs it.

## Next Steps
1. Tune the pool size.

## Critical Context
- The pool exhausts under the soak test.
"""

PIVCC = """[User Messages]
- tune the pool

---

[user] tune the pool"""


def main():
    s = Session()
    s.user("We are building the demo service: a cache in front of the database.")
    s.said("Understood. I will start with the layout.")
    for f in ["src/cache.rs", "src/db.rs", "src/api.rs", "src/config.rs", "src/main.rs"]:
        s.read(f)
    s.bash("git status", "On branch main\nnothing to commit, working tree clean")
    s.bash("kubectl get pods -n demo", "NAME READY STATUS\napi-0 1/1 Running")
    s.bash("grep -rn cache src", "src/cache.rs:1: cache")
    s.tool("todo", {"todos": [{"content": "wire the cache layer", "status": "in_progress"},
                              {"content": "tune the database pool", "status": "pending"}]},
           "[in_progress] wire the cache layer\n[pending] tune the database pool")
    s.said("Which store should back the cache: redis or memcached?")
    s.user("Redis, the team already runs it.")
    s.tool("bash", {"command": ["ls", "-la"]}, "error: command must be a string", error=True)
    for i in range(25):
        s.user(instruction(i))
        s.said("Noted.")
        s.user(f"Next, look at step {i} of the cache plan.")
        s.said(f"Step {i} is done.")
        if i % 6 == 0:
            s.tool("edit", {"path": "src/cache.rs", "edits": [{"oldText": "a", "newText": f"fn step{i}() {{}}"}]},
                   "Successfully replaced 1 block(s).")
    for i in range(25, 28):
        s.user(f"Check the request path, part {i}.")
        s.said("Checked.")
        s.user(instruction(i))
        s.said("Noted.")
    for i in range(8):
        s.user(f"Continue with the pool work, round {i}.")
        s.said(f"Round {i} done.")
    s.tool("edit", {"path": "src/api.rs", "edits": [{"oldText": "b", "newText": "fn route() {}"}]},
           "Successfully replaced 1 block(s).")
    s.tool("write", {"path": "docs/notes.md", "content": "notes\n" * 12}, "Wrote docs/notes.md")
    tail1 = s.user("Now tune the database pool.")
    s.said("Tuning the pool.")
    s.bash("cargo test -p pool", "test result: ok. 4 passed; 0 failed")
    s.compaction(tail1, FOREIGN)
    for i in range(6):
        s.user(f"Pool tuning, step {i}.")
        s.said(f"Pool step {i} done.")
    s.read("src/pool.rs")
    tail2 = s.user("Run the soak test again.")
    s.said("Running it.")
    s.bash("cargo test -p soak", "test result: ok. 2 passed; 0 failed")
    s.compaction(tail2, PIVCC)
    s.user("Where were we with the cache and the pool?")
    for f in ["src/db.rs", "src/config.rs", "src/main.rs", "src/cache.rs"]:
        s.read(f)
    s.bash("cd /work/demo && git status", "On branch main\nnothing to commit, working tree clean")
    s.bash("kubectl get pods -n demo", "NAME READY STATUS\napi-0 1/1 Running")
    s.bash("grep -rn cache src", "src/cache.rs:1: cache")
    s.tool("edit", {"path": "src/cache.rs", "edits": [{"oldText": "c", "newText": "fn expire() {}"}]},
           "Successfully replaced 1 block(s).")
    for i in range(4):
        s.user(f"Wrap up item {i}.")
        s.said(f"Item {i} wrapped.")
    tail3 = s.user("Write the release note.")
    s.said("Writing it.")
    s.compaction(tail3, PIVCC)
    s.user("Thanks.")
    s.said("Done.")
    with open("replay-session.jsonl", "w") as f:
        for line in s.lines:
            f.write(json.dumps(line) + "\n")


if __name__ == "__main__":
    main()
