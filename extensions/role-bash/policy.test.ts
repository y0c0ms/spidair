// role-bash decision: which bash lines a lead or manager may run. Every rule has an allowed and a refused example.
import { test } from "node:test";
import assert from "node:assert/strict";
import { decideBash, lex, refusalMessage, RESTRICTED_ROLES, roleOf } from "./policy.ts";

const allowed = (command: string) => assert.deepEqual(decideBash(command), { allowed: true }, command);
const refused = (command: string, rule: string) => {
  const v = decideBash(command);
  assert.equal(v.allowed, false, `${command} should be refused`);
  if (!v.allowed) assert.equal(v.rule, rule, `${command}: ${v.detail}`);
};

test("allowed: git, checks and read-only commands", () => {
  for (const c of [
    "git status",
    "git diff --stat",
    "git log --oneline -5",
    "git show HEAD",
    "git fetch origin",
    "git merge origin/lead-bash",
    "git rebase origin/main",
    "git cherry-pick abc123",
    "git worktree add ~/src/dev/x -b x origin/main",
    "git rev-parse --abbrev-ref HEAD",
    "git merge-base HEAD origin/main",
    "git add -A",
    "git commit -m 'merge lead branch'",
    "git stash list",
    "git branch --show-current",
    "git branch -d feature-x",
    "tools/gate.sh fast",
    "engine/tools/gate.sh full",
    "npm test",
    "npm run preflight",
    "node --test extensions/role-bash/policy.test.ts",
    "node --test --test-name-pattern=role extensions/role-bash/policy.test.ts",
    "cargo nextest run -p spidair-session",
    "cargo clippy -p x --all-targets -- -D warnings",
    "cargo +stable test",
    "cargo deny check",
    "ls -la",
    "cat README.md",
    "head -n 5 a.txt",
    "tail -n 5 a.txt",
    "wc -l a.txt",
    "grep -rn foo extensions",
    "rg foo extensions",
    "find . -name '*.ts'",
    "du -sh .",
    "df -h",
    "cd ~/src/dev/lead-bash",
    "echo hello",
    "pwd",
    "date",
    "date -u",
  ]) {
    allowed(c);
  }
});

test("git global options -C and -c are skipped when finding the subcommand", () => {
  allowed("git -C ~/src/dev/lead-bash status");
  allowed("git -c user.name=lead commit -m msg");
  allowed("git --no-pager log -1");
  refused("git -C ~/x", "git");
  refused("git --version", "git");
  refused("git -c core.pager='sh -c \"rm -rf x\"' log", "git-config");
  refused("git -c core.sshCommand=evil fetch", "git-config");
  refused("git -c alias.x=!rm log", "git-config");
});

test("git subcommands outside the list are refused", () => {
  for (const c of ["git reset --hard", "git checkout main", "git clean -fd", "git clone x", "git config user.name x", "git gc"]) {
    refused(c, "git");
  }
});

test("compound lines: every command must pass (&&, ;, ||, |, &, newline)", () => {
  allowed("git status && git diff");
  allowed("git status; echo done");
  allowed("echo hi | grep h");
  allowed("git status & echo bg");
  refused("git status && rm -rf x", "program");
  refused("git status; rm x", "program");
  refused("git status || rm x", "program");
  refused("echo a | rm", "program");
  refused("git status & rm x", "program");
  refused("git status\nrm x", "program");
  refused("git status\n\nrm x", "program");
});

test("quotes keep separators and operators literal", () => {
  allowed('echo "a; rm x"');
  allowed("echo 'a && rm x'");
  allowed("git log --format='%h | %s'");
  allowed('echo "a\\"b; c"');
  refused('echo "unterminated', "syntax");
  refused("echo 'unterminated", "syntax");
  refused("echo \\", "syntax");
});

test("command substitution is refused, also inside double quotes", () => {
  refused("echo $(rm x)", "substitution");
  refused("echo `rm x`", "substitution");
  refused('echo "$(rm x)"', "substitution");
  refused("git log $(cat list)", "substitution");
  allowed("echo '$(not run)'");
  allowed("echo '`not run`'");
});

test("heredocs, subshells, groups and brace expansion are refused", () => {
  refused("cat <<EOF\nx\nEOF", "heredoc");
  refused("cat <<< x", "heredoc");
  refused("(rm x)", "subshell");
  refused("echo {a,b}", "brace");
  refused("{ rm x; }", "brace");
  allowed("find . -name x -print");
  refused("find . -name x -exec echo {} \\;", "find");
});

test("env prefixes and assignments are refused", () => {
  refused("FOO=1 git status", "assignment");
  refused("FOO=1", "assignment");
  refused("PATH=/x git status", "assignment");
});

test("redirections: > and >> refused to a file, allowed to /tmp and /dev/null", () => {
  refused("echo x > f", "redirect");
  refused("echo x >> f", "redirect");
  refused("echo x > ../f", "redirect");
  refused("echo x >/tmp/../etc/x", "redirect");
  refused("echo x > $HOME/f", "redirect");
  refused("echo x > /tmp/$X", "redirect");
  refused("echo x > *.txt", "redirect");
  refused("echo x >| f", "redirect");
  refused("echo x &> f", "redirect");
  refused("git status >", "redirect");
  refused("echo x >", "redirect");
  allowed("echo x > /tmp/a.txt");
  allowed("echo x >> /tmp/a.txt");
  allowed("git log > /tmp/log.txt");
  allowed("echo x > /dev/null");
  allowed("git status >/dev/null 2>&1");
  allowed("git status 2>&1");
  allowed("git status 2>/dev/null");
  allowed("git status &>/dev/null");
  allowed("cat < input.txt");
});

test("tee into a file is refused (tee is not an allowed program)", () => {
  refused("tee out.txt", "tee");
  refused("echo x | tee f", "tee");
  refused("echo x | tee -a /tmp/x", "tee");
});

test("git push to main or master is refused in every refspec form", () => {
  for (const c of [
    "git push origin main",
    "git push origin master",
    "git push origin HEAD:main",
    "git push origin +main",
    "git push origin :main",
    "git push origin refs/heads/main",
    "git push origin '*:main'",
    "git push origin main:feature",
    "git push origin HEAD:refs/heads/master",
    "git push -f origin +refs/heads/main:refs/heads/main",
    "git -C x push origin main",
    "git push origin feat HEAD:main",
  ]) {
    refused(c, "push-main");
  }
});

test("git push --all, --mirror, --tags and a bare push are refused", () => {
  refused("git push --all origin", "push-all");
  refused("git push --mirror origin", "push-all");
  refused("git push --tags origin", "push-all");
  refused("git push", "push-no-refspec");
  refused("git push origin", "push-no-refspec");
  refused("git push origin HEAD", "push-head");
  refused("git push origin '*'", "push-main");
  refused("git push origin 'refs/heads/*:refs/heads/*'", "push-main");
});

test("git push to a feature branch is allowed", () => {
  allowed("git push origin lead-bash");
  allowed("git push origin HEAD:lead-bash");
  allowed("git push -u origin lead-bash");
  allowed("git push --force-with-lease origin feature/x");
  allowed("git push origin refs/heads/feature-x");
  allowed("git push origin 'HEAD:refs/heads/feat'");
  allowed("git push origin :old-feature");
});

test("git branch: deleting, renaming or forcing main or master is refused", () => {
  refused("git branch -D main", "branch-main");
  refused("git branch -d master", "branch-main");
  refused("git branch -m main old", "branch-main");
  refused("git branch -f main HEAD~1", "branch-main");
  refused("git branch --delete main", "branch-main");
  allowed("git branch -D feature-x");
  allowed("git branch main-notes");
  allowed("git branch");
});

test("git --output writes only to /tmp or /dev/null", () => {
  refused("git diff --output=/home/x/out.patch", "git");
  refused("git diff --output /home/x/out.patch", "git");
  allowed("git diff --output=/tmp/out.patch");
  allowed("git diff --output /dev/null");
});

test("find: -delete, -exec, -execdir, -ok, -okdir, -fprint are refused; -name is allowed", () => {
  refused("find . -delete", "find");
  refused("find . -name x -exec rm {} +", "find");
  refused("find . -execdir sh {} ;", "find");
  refused("find . -ok rm {} ;", "find");
  refused("find . -okdir rm {} ;", "find");
  refused("find . -fprint /tmp/x", "find");
  allowed("find . -name x");
  allowed("find . -name '*.ts' -type f");
});

test("eb: allowed only when the wrapped command is itself allowed (validated recursively)", () => {
  allowed("eb git status");
  allowed("eb cargo nextest run -p spidair-session");
  allowed("eb tools/gate.sh fast");
  allowed("eb npm test");
  allowed("~/scr/eb npm run preflight");
  allowed("eb status");
  refused("eb rm -rf x", "program");
  refused("eb rm x", "program");
  refused("eb sh -c 'rm x'", "program");
  refused("eb git push origin main", "push-main");
  refused("eb cargo build", "cargo");
  refused("eb git reset --hard", "git");
  refused("eb", "eb");
  refused("eb --help", "eb");
  refused("~/scr/eb rm x", "program");
  refused("eb eb rm x", "program");
  refused("eb git status > f", "redirect");
});

test("cargo: only nextest, clippy, check, test, deny, metadata, tree", () => {
  for (const c of ["cargo nextest run", "cargo clippy", "cargo check", "cargo test", "cargo deny check", "cargo metadata", "cargo tree"]) {
    allowed(c);
  }
  refused("cargo build", "cargo");
  refused("cargo run", "cargo");
  refused("cargo install x", "cargo");
  refused("cargo --config x test", "cargo");
  refused("cargo test --config build.rustc-wrapper=x", "cargo");
  refused("cargo", "cargo");
});

test("npm and node: only npm test, npm run preflight, node --test", () => {
  refused("npm install", "program");
  refused("npm run build", "program");
  refused("npm exec x", "program");
  refused("node -e 'process.exit(0)'", "program");
  refused("node script.mjs", "program");
  refused("node --test --import ./evil.mjs", "node-test");
  allowed("node --test");
  allowed("node --test extensions/a.test.ts extensions/b.test.ts");
});

test("programs outside the list are refused, including absolute paths and shells", () => {
  for (const c of ["rm x", "mv a b", "cp a b", "sed -i s/a/b/ f", "bash x.sh", "/bin/ls", "python3 x.py", "curl x", "touch f", "mkdir d", "sh -c x", "xargs rm"]) {
    refused(c, "program");
  }
  refused("tools/gate.sh/../../x", "program");
  refused("engine/tools/gate.sh2", "program");
});

test("rg --pre and date -s are refused", () => {
  refused("rg --pre sh foo", "rg");
  refused("rg --pre=sh foo", "rg");
  refused("date -s '2000-01-01'", "date");
  refused("date --set 2000", "date");
  allowed("rg foo");
});

test("node --test options that can run a program or write a file are refused", () => {
  refused("node --test --test-reporter-destination=/home/x/r.txt", "node-test");
});

test("expansion in the program name or in git arguments is refused", () => {
  refused("$GIT status", "program");
  refused("git push origin $BRANCH", "git");
  refused('git push origin "$BRANCH"', "git");
  refused("g*t status", "program");
  refused("git push origin feat*", "push-main");
});

test("parse: an empty line, a redirect with no command, and a dangling separator are refused", () => {
  refused("", "program");
  refused("   ", "program");
  refused("> /tmp/x", "program");
});

test("lex: words, quotes and redirects come out as the shell reads them", () => {
  const [seg] = lex("git log --format='%h x' 2>/dev/null");
  assert.deepEqual(
    seg.words.map((w) => w.value),
    ["git", "log", "--format=%h x"],
  );
  // The fd number before an operator is not a word: 2> is the > operator.
  assert.deepEqual(seg.redirects.map((r) => [r.op, r.target.value]), [[">", "/dev/null"]]);
});

test("role: the tag in the child's system prompt names the agent; the main session has none", () => {
  assert.equal(roleOf('<active_agent name="spidair-lead"/>\n\nYou lead one area.'), "spidair-lead");
  assert.equal(roleOf('<active_agent name="spidair-manager"/>\n\nYou are the manager.'), "spidair-manager");
  assert.equal(roleOf('<active_agent name="spidair-worker"/>'), "spidair-worker");
  assert.equal(roleOf("You are Claude Code, a coding assistant."), undefined);
  assert.equal(roleOf(undefined), undefined);
  assert.equal(roleOf(42), undefined);
  assert.equal(roleOf(""), undefined);
  assert.ok(RESTRICTED_ROLES.has("spidair-lead"));
  assert.ok(RESTRICTED_ROLES.has("spidair-manager"));
  assert.equal(RESTRICTED_ROLES.has("spidair-worker"), false);
  assert.equal(RESTRICTED_ROLES.has("unknown"), false);
});

test("refusal text names the role and the rule, and tells the lead to delegate edits", () => {
  const v = decideBash("echo x > f");
  assert.equal(v.allowed, false);
  if (v.allowed) return;
  const text = refusalMessage("spidair-lead", v);
  assert.equal(
    text,
    "bash is restricted for role spidair-lead: redirect: '> f' writes outside /tmp and /dev/null. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker.",
  );
  assert.match(text, /delegate file edits to a worker/);
  assert.match(text, /redirect/);
});
