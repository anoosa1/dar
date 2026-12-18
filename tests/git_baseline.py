"""Opt-in, matched smart HTTP workloads. See docs/git-baseline.md."""

import argparse
import base64
import contextlib
import csv
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
FIXTURE = TARGET / "fast/examples/git_baseline"
GIT = shutil.which("git")


def git(cwd, *args, auth=None):
    env = os.environ.copy()
    if auth:
        env.update(GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="http.extraHeader",
                   GIT_CONFIG_VALUE_0="Authorization: Basic " + auth)
    return subprocess.run([GIT, *args], cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, check=True, timeout=180).stdout.strip()


class Bare(BaseHTTPRequestHandler):
    """git-http-backend plus the corresponding raw Git operations for Dar's web calls."""

    def log_message(self, *args):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        repo = Path.cwd() / "project.git"
        headers = {}
        if url.path == "/repositories":
            out = git(repo, "for-each-ref", "--format=%(refname)", "refs/heads")
        elif url.path == "/tree":
            out = git(repo, "ls-tree", "-l", "main")
        elif url.path == "/merge" and self.command == "POST":
            base = git(repo, "rev-parse", "main").decode()
            head = git(repo, "rev-parse", "topic").decode()
            tree = git(repo, "merge-tree", "--write-tree", base, head).decode()
            out = git(repo, "commit-tree", tree, "-p", base, "-p", head, "-m", "Merge")
            git(repo, "update-ref", "refs/heads/main", out.decode(), base)
        elif url.path in ("/project.git/info/refs", "/project.git/git-upload-pack",
                          "/project.git/git-receive-pack"):
            env = dict(os.environ, GIT_PROJECT_ROOT=str(Path.cwd()), GIT_HTTP_EXPORT_ALL="1",
                       PATH_INFO=url.path, QUERY_STRING=url.query, REMOTE_USER="benchmark",
                       REQUEST_METHOD=self.command, HTTP_GIT_PROTOCOL=self.headers.get("Git-Protocol", ""),
                       CONTENT_TYPE=self.headers.get("Content-Type", ""), CONTENT_LENGTH=str(len(body)))
            response = subprocess.run([GIT, "http-backend"], env=env, input=body,
                                      stdout=subprocess.PIPE, check=True, timeout=180)
            meta, out = response.stdout.split(b"\r\n\r\n", 1)
            headers = dict(line.split(": ", 1) for line in meta.decode().splitlines())
        else:
            return self.send_error(404)
        self.send_response(int(headers.pop("Status", "200").split()[0]))
        for key, value in headers.items():
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    do_POST = do_GET


def serve_bare():
    import selectors
    with HTTPServer(("127.0.0.1", 0), Bare) as server, selectors.DefaultSelector() as events:
        events.register(server, selectors.EVENT_READ)
        events.register(sys.stdin, selectors.EVENT_READ)
        print(json.dumps({"base": f"http://127.0.0.1:{server.server_port}", "pids": [os.getpid()]}),
              flush=True)
        while events.select()[0][0].fileobj is server:
            server.handle_request()


@contextlib.contextmanager
def server(work, kind, probe):
    env = dict(os.environ, DAR_CLIENT_DIST=str(TARGET / "client-fast"),
               DAR_RUST_MODULE=str(TARGET / "wasm32-unknown-unknown/release/dar_module.wasm"),
               DAR_RUST_RUNTIME=str(TARGET / "fast/dar-runtime"))
    if kind == "bare":
        git(work, "init", "-q", "--bare", "-b", "main", "project.git")
        cmd = [sys.executable, __file__, "--serve"]
    else:
        cmd = [FIXTURE, "--native"] if kind == "native" else [FIXTURE]
    if probe:
        cmd = probe.instrument(work, kind, cmd, env)
    with subprocess.Popen(cmd, cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env) as p:
        try:
            line = p.stdout.readline()
            if kind != "bare":
                if line != b"ready\n":
                    raise RuntimeError("Dar fixture failed to start")
                config = json.loads((work / "lab/session").read_bytes())
            else:
                config = json.loads(line)
            yield config
        finally:
            p.stdin.close()
            if p.wait(timeout=60):
                raise RuntimeError(f"{kind} fixture exited with {p.returncode}")


def history(work, size):
    """The exact same three commits are sent to both servers."""
    repo = work / "source"
    git(work, "init", "-q", "-b", "main", "source")
    for n in range(size):
        name = f"file-{n:04}.txt"
        (repo / name).write_text(hashlib.sha256(name.encode()).hexdigest() + "\n")
    git(repo, "add", ".")
    git(repo, "commit", "-qm", "Import")
    initial = git(repo, "rev-parse", "HEAD").decode()
    for branch, name in [("main", "file-0000.txt"), ("topic", "file-0001.txt")]:
        git(repo, "checkout", "-qB", branch, initial)
        (repo / name).write_text(branch + "\n")
        git(repo, "commit", "-qam", branch)
    return repo, initial


def writes(pids):
    return sum(int(line.split()[1]) for pid in pids
               for line in Path(f"/proc/{pid}/io").read_text().splitlines()
               if line.startswith("write_bytes:"))


def sample(work, size, kind, config, repo, initial, probe):
    measurements = []
    dar = kind != "bare"
    base = config["base"]
    folder = config.get("id")
    remote = base + (f"/dav/git/{folder}.git" if dar else "/project.git")
    auth = base64.b64encode(("admin:" + config["secret"]).encode()).decode() if dar else None

    def web(action, body=None):
        path = "/repositories" if action == "list" else f"/{action}"
        headers = {}
        if dar:
            path = "/api/v1/git" + (path if action == "list" else f"/repositories/{folder}{path}")
            headers = {"cookie": config["cookie"], "x-csrf-token": config["csrf"],
                       "origin": base, "content-type": "application/json"}
        with contextlib.closing(http.client.HTTPConnection(urlsplit(base).netloc, timeout=180)) as c:
            c.request("POST" if body else "GET", path, json.dumps(body) if body else None, headers)
            response = c.getresponse()
            data = response.read()
            if response.status not in (200, 201):
                raise RuntimeError(f"{action}: HTTP {response.status}")
            return data

    def measure(action, func, *args, **kwargs):
        if probe:
            probe.begin(work, kind)
        before = writes(config["pids"])
        start = time.perf_counter_ns()
        result = func(*args, **kwargs)
        elapsed = (time.perf_counter_ns() - start) / 1e6
        row = dict(files=size, server=kind, op=action, ms=elapsed,
                   bytes=writes(config["pids"]) - before)
        if probe:
            row.update(probe.end(work, kind, action))
            if kind == "native":
                assert row["rows"][2:6] == [0, 0, 0, 0], "Native Git crossed into Folder History"
                assert row["rows"][0] < 50, "Native Git scanned Files"
        measurements.append(row)
        return result

    main = git(repo, "rev-parse", "main").decode()
    head = git(repo, "rev-parse", "topic").decode()
    measure("import", git, repo, "push", "-q", remote, f"{initial}:refs/heads/main", auth=auth)
    if kind == "dar":
        # Only move the disposable cache in our newly created root.
        (work / f"lab/state/git/{folder}.git").rename(work / "old-cache")
    else:
        objects = "project.git/objects" if not dar else f"lab/state/repositories/{folder}.git/objects"
        for path in (work / objects).rglob("*"):
            if path.is_file():
                with path.open("rb") as f:
                    os.fsync(f.fileno())
                    os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
    for phase in ("cold", "warm"):
        clone = work / f"{kind}-{phase}"
        measure(phase, git, work, "clone", "-q", remote, str(clone), auth=auth)
        assert git(clone, "rev-parse", "HEAD").decode() == initial
        assert len(list(clone.glob("*.txt"))) == size
    measure("fetch", git, clone, "fetch", "-q", "origin", auth=auth)
    measure("push", git, repo, "push", "-q", remote, "main", auth=auth)
    git(repo, "push", "-q", remote, "topic", auth=auth)
    if dar:
        web("issues", {"kind": "pull", "title": "Merge", "base": "main", "head": "topic"})
    listing = measure("list", web, "list")
    assert len(json.loads(listing)) == 1 if dar else b"refs/heads/main" in listing
    if dar:
        warm = measure("warm-list", web, "list")
        assert json.loads(warm) == json.loads(listing)
        if probe:
            row = measurements[-1]
            assert row["rows"][2:6] == [0, 0, 0, 0], "Warm list walked versions or trees"
            assert row["git"] == (1 if kind == "native" else 0), "Warm list walked Git history"
    tree = measure("tree", web, "tree")
    assert len(json.loads(tree)["entries"] if dar else tree.splitlines()) == size
    merge = measure("merge", web, "merge", {
        "base": "main", "head": "topic", "baseSha": main, "headSha": head, "mode": "merge"})
    git(clone, "fetch", "-q", "origin", auth=auth)
    tip = git(clone, "rev-parse", "origin/main").decode()
    assert tip == (json.loads(merge)["sha"] if dar else merge.decode())
    assert git(clone, "show", "origin/main:file-0001.txt") == b"topic"
    assert git(clone, "show", "origin/main:file-0000.txt") == b"main"
    return measurements


def run(args):
    probe = None
    if args.counters:
        import git_counters
        probe = git_counters
        probe.build(ROOT)
    # Never inherit a checkout, configuration overrides or tracing from the caller.
    for key in list(os.environ):
        if key.startswith("GIT_"):
            del os.environ[key]
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                      GIT_TERMINAL_PROMPT="0", GIT_AUTHOR_NAME="Bench", GIT_COMMITTER_NAME="Bench",
                      GIT_AUTHOR_EMAIL="bench@example.test", GIT_COMMITTER_EMAIL="bench@example.test",
                      GIT_AUTHOR_DATE="2026-01-01T00:00:00Z", GIT_COMMITTER_DATE="2026-01-01T00:00:00Z")
    for i in range(args.runs):
        results = []
        for size in args.sizes:
            with tempfile.TemporaryDirectory(prefix="dar-git-baseline-") as directory:
                work = Path(directory)
                os.environ["HOME"] = directory
                repo, initial = history(work, size)
                kinds = ("bare", "dar") if size <= 2000 else ("bare",)
                if args.native:
                    kinds = ("native",)
                for kind in kinds[::1 if i % 2 == 0 else -1]:
                    with server(work, kind, probe) as config:
                        results.extend(sample(work, size, kind, config, repo, initial, probe))
        # Never publish a partial round if cloning or the post-merge check fails.
        print("\n".join(map(json.dumps, results)), flush=True)


def report(timings, counters):
    """Join ordinary samples to one separate trace per workload."""
    groups = {}
    for path, traced in [(timings, False), (counters, True)]:
        with path.open() as stream:
            for line in stream:
                row = json.loads(line)
                if ("git" in row) != traced:
                    raise ValueError(f"Wrong measurement type in {path}")
                key = row["files"], row["server"], row["op"]
                samples, probes = groups.setdefault(key, ([], []))
                (probes if traced else samples).append(row)
    counts = {len(samples) for samples, _ in groups.values()}
    if len(counts) != 1 or 0 in counts or any(len(p) != 1 for _, p in groups.values()):
        raise ValueError("Expected equal sample counts and one trace per operation")
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["files", "server", "operation", "samples", "median_ms", "p95_ms",
                     "median_write_bytes", "p95_write_bytes", "git_processes", "flushes",
                     "traced_ms", "pack_ms", "row_visits", "row_writes", "entry_blob_visits",
                     "entry_blob_writes", "version_visits", "version_writes", "tree_visits",
                     "tree_writes", "other_history_visits", "other_history_writes"])
    for key, (samples, [probe]) in groups.items():
        times = sorted(s["ms"] for s in samples)
        sizes = sorted(s["bytes"] for s in samples)
        index = math.ceil(0.95 * len(samples)) - 1
        writer.writerow([*key, len(samples), round(median(times), 2), round(times[index], 2),
                         int(median(sizes)), sizes[index], probe["git"], probe["syncs"],
                         round(probe["ms"], 2), probe["pack_ms"], probe["visits"],
                         probe["writes"], *probe["rows"]])


if __name__ == "__main__":
    if sys.argv[1:] == ["--serve"]:
        serve_bare()
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--runs", type=int, default=1)
        parser.add_argument("--sizes", type=int, nargs="+", default=[100, 1500, 2100])
        parser.add_argument("--counters", action="store_true")
        parser.add_argument("--native", action="store_true", help="Run only the isolated Dar native pilot")
        parser.add_argument("--report", nargs=2, type=Path, metavar=("TIMINGS", "COUNTERS"))
        args = parser.parse_args()
        if args.report:
            report(*args.report)
        elif args.runs < 1 or any(n < 2 for n in args.sizes):
            parser.error("Use at least one round and two files")
        else:
            run(args)
