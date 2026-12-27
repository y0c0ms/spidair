"""The browser-agent scripts with a stand-in browser and a stand-in fork: a run that ends early leaves nothing, and a named daemon is the one used."""
import json, os, pathlib, shutil, signal, subprocess, tempfile, time, unittest

SCRIPTS = pathlib.Path(__file__).resolve().parent / "browser-agent"
RUNS = ("input-e2e.mjs", "picker-e2e.mjs", "viewport-e2e.mjs")
# The MCP SDK's client: it writes down how it would start the server, and every command is refused.
SDK_CLIENT = "exports.Client = class { async connect() {} async callTool() { return { isError: true, content: [] }; } async close() {} };\n"
SDK_STDIO = """exports.StdioClientTransport = class { constructor(options) {
  require("node:fs").writeFileSync(process.env.STARTED, JSON.stringify(options)); } };
"""
MANIFEST_KEY = "a2V5"


def node(source):
    out = subprocess.run(["node", "--input-type=module", "-e", source], cwd=SCRIPTS, capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr
    return json.loads(out.stdout)


@unittest.skipUnless(os.path.isdir("/proc/self"), "the scripts read /proc")
class BrowserAgent(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.tmp = self.root / "tmp"
        self.tmp.mkdir()
        self.write("fork/packages/mcp/package.json", "{}")
        self.write("fork/packages/mcp/node_modules/ws/index.js", "module.exports = class {};\n")
        sdk = "fork/packages/mcp/node_modules/@modelcontextprotocol/sdk/client"
        self.write(f"{sdk}/index.js", SDK_CLIENT)
        self.write(f"{sdk}/stdio.js", SDK_STDIO)
        self.write("extension/manifest.json", json.dumps({"key": MANIFEST_KEY}))
        self.write("extension/background.js", "")
        self.write("identity.json", '{"secret": "the pairing"}')
        self.write("profile/Default/Preferences", "{}")
        self.write("profile/Default/Cookies", "a sign-in")
        # It starts a child of its own, as a browser does, and stays.
        self.write("chromium", f'#!/bin/sh\necho $$ >> "{self.root}/pids"\nsleep 300 &\necho $! >> "{self.root}/pids"\nwait\n').chmod(0o755)

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def start(self, script, *args):
        env = {**os.environ, "TMPDIR": str(self.tmp), "HOME": str(self.root / "home"), "STARTED": str(self.root / "started")}
        command = ["node", str(SCRIPTS / script), "--fork", str(self.root / "fork"), *args]
        return subprocess.Popen(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, start_new_session=True)

    def e2e(self, script, chromium):
        return self.start(script, "--extension", str(self.root / "extension"), "--identity", str(self.root / "identity.json"), "--profile",
                          str(self.root / "profile"), "--out", str(self.root / "out"), "--chromium", str(chromium))

    def alive(self):
        pids = (self.root / "pids").read_text().split()
        for pid in pids:
            self.addCleanup(lambda p=pid: self.running(p) and os.kill(int(p), signal.SIGKILL))
        return [pid for pid in pids if self.running(pid)]

    @staticmethod
    def running(pid):
        try:
            return pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
        except OSError:
            return False

    def test_a_run_without_its_browser_leaves_no_identity_behind(self):
        for script in RUNS:
            with self.subTest(script=script):
                run = self.e2e(script, self.root / "no-browser")
                out, _ = run.communicate(timeout=60)
                self.assertEqual(run.returncode, 1, out)
                self.assertIn("no-browser", out)
                self.assertEqual(list(self.tmp.iterdir()), [], out)

    def test_an_interrupted_run_ends_its_browser_and_leaves_no_identity_behind(self):
        for script in RUNS:
            for how in (signal.SIGINT, signal.SIGTERM):
                with self.subTest(script=script, how=how):
                    (self.root / "pids").write_text("")
                    run = self.e2e(script, self.root / "chromium")
                    until = time.monotonic() + 30
                    while len((self.root / "pids").read_text().split()) < 2 and time.monotonic() < until:
                        time.sleep(0.05)
                    self.assertTrue(list(self.tmp.glob("*/home/identity.json")), "the copy is there while it runs")
                    run.send_signal(how)
                    out, _ = run.communicate(timeout=60)
                    self.assertEqual(run.returncode, 128 + how, out)
                    until = time.monotonic() + 5
                    while self.alive() and time.monotonic() < until:
                        time.sleep(0.05)
                    self.assertEqual(self.alive(), [])
                    self.assertEqual(list(self.tmp.iterdir()), [], out)

    def test_view_stop_uses_the_daemon_it_is_given(self):
        named = self.write("named/daemon.json", json.dumps({"port": 1, "viewToken": "t"}))
        run = self.start("view-stop.mjs", "--daemon-json", str(named))
        out, _ = run.communicate(timeout=60)
        self.assertIn("view socket refused", out)  # port 1 of the named file; the default file does not exist, which takes 30 s to say
        started = json.loads((self.root / "started").read_text())
        self.assertEqual(started["env"]["BROWSER_MCP_HOME"], str(named.parent))

    def test_a_picture_from_before_the_move_is_no_highlight(self):
        source = """import { highlight } from "./lib.mjs";
        const seen = [{ at: 1, jpeg: "off" }, { at: 5, jpeg: "off" }, { at: 6, jpeg: "on" }];
        const says = (since, frames) => { const h = highlight(frames, since, "off"); return [h.ok, h.jpeg ?? null]; };
        console.log(JSON.stringify([says(2, seen), says(2, seen.slice(0, 1)), says(2, seen.slice(0, 2)), says(2, [])]));"""
        self.assertEqual(node(source), [[True, "on"], [False, None], [False, "off"], [False, None]])

    def test_the_size_after_a_reload_is_the_one_of_the_new_page(self):
        # The animated page sends frames all the time: the first ones after the command are still the old page's.
        source = """import { sizeAfter } from "./lib.mjs";
        const frames = []; const push = (width, url = "article.html") => frames.push({ at: performance.now(), width, height: 1, url });
        const timer = setInterval(() => push(reloaded ? 1280 : 1200), 5); let reloaded = false;
        const reload = () => new Promise((done) => setTimeout(() => { reloaded = true; done(); }, 100));
        const lost = await sizeAfter(frames, reload, (f) => f.url === "article.html", { samePage: true, settleMs: 100 });
        clearInterval(timer); reloaded = false;
        const still = await sizeAfter(frames, async () => { push(1200, "still"); }, (f) => f.url === "still", { settleMs: 10 });
        const none = await sizeAfter(frames, async () => {}, (f) => f.url === "still", { settleMs: 10 });
        console.log(JSON.stringify([lost.width, still.width, none]));"""
        self.assertEqual(node(source), [1280, 1200, None])


if __name__ == "__main__":
    unittest.main()
