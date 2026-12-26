"""install.sh: which server gets the token, who can see it, and which version an archive given by --from is (a temp HOME, a server of its own)."""
import hashlib, http.server, io, json, os, pathlib, subprocess, tarfile, tempfile, threading, unittest

INSTALL = pathlib.Path(__file__).resolve().parent / "install.sh"
NOWHERE = "http://127.0.0.1:9"  # the proxy of every address but this machine: no test reaches a real server


def binary(version):
    return f"#!/bin/sh\necho 'spidair {version}'\n".encode()


def archive(version):
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as tar:
        member = tarfile.TarInfo("spidair")
        member.size, member.mode = len(binary(version)), 0o755
        tar.addfile(member, io.BytesIO(binary(version)))
    return out.getvalue()


class Server:
    """A Forgejo with one release of `repo`; it keeps the path and the Authorization of every request."""

    def __init__(self, repo="me/spidair", version="0.3.0"):
        name, data = f"spidair-{version}-x86_64-unknown-linux-gnu.tar.gz", archive(version)
        files = f"/{repo}/releases/download/v{version}"
        assets = [{"name": name, "browser_download_url": f"http://elsewhere.example.test{files}/{name}"}]
        answers = {f"/api/v1/repos/{repo}/releases": json.dumps([{"tag_name": f"v{version}", "assets": assets}]).encode(),
                   f"{files}/{name}": data, f"{files}/SHA384SUMS": f"{hashlib.sha384(data).hexdigest()}  {name}\n".encode()}
        self.requests = requests = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                path = self.path.split("?")[0]
                requests.append((path, self.headers.get("Authorization")))
                body = answers.get(path)
                self.send_response(200 if body is not None else 404)
                self.send_header("Content-Length", str(len(body or b"")))
                self.end_headers()
                self.wfile.write(body or b"")

            def log_message(self, *_):
                pass

        self.http = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.http.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.http.server_address[1]}"

    def close(self):
        self.http.shutdown()
        self.http.server_close()


class InstallSources(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.home = self.root / "home"
        # Every program the script starts with the token near: its arguments are what any local user can read.
        for name in ("curl", "python3"):
            real = subprocess.run(["bash", "-c", f"command -v {name}"], capture_output=True, text=True, check=True).stdout.strip()
            self.write(f"bin/{name}", f'#!/bin/bash\nprintf "%s\\n" "{name} $*" >> "{self.root}/arguments"\nexec {real} "$@"\n'.encode())

    def write(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        path.chmod(0o755)
        return path

    def server(self, **options):
        server = Server(**options)
        self.addCleanup(server.close)
        return server

    def settings(self, **update):
        self.write("home/.config/spidair/agent/settings.json", json.dumps({"update": update}).encode())

    def install(self, *args, cwd=None, **env):
        env = {"PATH": f"{self.root}/bin:/usr/bin:/bin", "HOME": str(self.home), "https_proxy": NOWHERE, "http_proxy": NOWHERE,
               "no_proxy": "127.0.0.1", **env}
        return subprocess.run(["/bin/bash", str(INSTALL), *args], cwd=cwd or self.root, env=env, capture_output=True, text=True)

    def installed(self):
        return os.readlink(self.home / ".local/lib/spidair/current")

    def test_the_token_of_the_settings_goes_to_the_server_of_the_settings(self):
        server = self.server()
        self.settings(baseUrl=server.url + "/", repo="me/spidair", token="tok-settings")
        out = self.install()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(self.installed(), "versions/0.3.0")
        self.assertEqual({auth for _, auth in server.requests}, {"token tok-settings"})
        self.assertEqual(len(server.requests), 3)

    def test_another_server_does_not_get_the_token_of_the_settings(self):
        home, other = self.server(), self.server(repo="y0c0ms/spidair")
        self.settings(baseUrl=home.url, repo="me/spidair", token="tok-settings")
        for given in ({"SPIDAIR_UPDATE_URL": other.url}, {}):
            args = [] if given else ["--base-url", other.url]
            out = self.install(*args, **given)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual({auth for _, auth in other.requests}, {None})
        self.assertEqual(home.requests, [])
        out = self.install("--base-url", other.url, SPIDAIR_UPDATE_TOKEN="tok-given")
        self.assertEqual(other.requests[-1][1], "token tok-given")
        # Named again, it is the server of the settings.
        self.assertEqual(self.install("--base-url", home.url).returncode, 0)
        self.assertEqual({auth for _, auth in home.requests}, {"token tok-settings"})

    def test_the_token_is_in_no_program_s_arguments(self):
        server = self.server()
        self.settings(baseUrl=server.url, repo="me/spidair", token="tok-settings")
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual(self.install(SPIDAIR_UPDATE_TOKEN="tok-given").returncode, 0)
        arguments = (self.root / "arguments").read_text()
        self.assertIn("curl ", arguments)
        self.assertNotIn("tok-", arguments)

    def test_an_archive_or_binary_is_installed_as_the_version_it_reports(self):
        self.write("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz", archive("0.1.1"))
        self.write("spidair-0.2.0-rc.1-x86_64.tar.gz", archive("0.2.0-rc.1"))
        self.write("here/spidair", binary("9.9.9"))
        self.write("bin/spidair", binary("0.0.1"))  # another one on PATH
        for name, cwd, version in (("spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz", None, "0.1.1"),
                                   ("./spidair-0.2.0-rc.1-x86_64.tar.gz", None, "0.2.0-rc.1"), ("spidair", self.root / "here", "9.9.9")):
            with self.subTest(name=name):
                out = self.install("--from", name, cwd=cwd)
                self.assertEqual(out.returncode, 0, out.stderr)
                self.assertEqual(self.installed(), f"versions/{version}")
        out = self.install("--from", "spidair-0.1.1-x86_64-unknown-linux-gnu.tar.gz", "--version", "0.1.2")
        self.assertEqual(out.returncode, 1)
        self.assertIn("reports spidair 0.1.1, expected 0.1.2", out.stderr)

    def test_a_failed_install_changes_nothing_and_leaves_nothing(self):
        lib = self.home / ".local/lib/spidair"
        self.write("good", binary("0.1.0"))
        self.assertEqual(self.install("--from", "good").returncode, 0)
        keep = self.write("home/.local/lib/spidair/keep/file", b"")
        for version in ("../../keep", "", "/tmp"):  # what a binary says is a folder name only when it is a version
            with self.subTest(version=version):
                self.write("bad", binary(version))
                self.assertEqual(self.install("--from", "bad").returncode, 1)
        out = self.install("--base-url", self.server().url)  # it has no release of this repository
        self.assertEqual(out.returncode, 1)
        self.assertNotIn("downloading", out.stdout)
        self.assertTrue(keep.exists())
        self.assertEqual((os.readlink(lib / "current"), os.listdir(lib / "versions")), ("versions/0.1.0", ["0.1.0"]))


if __name__ == "__main__":
    unittest.main()
