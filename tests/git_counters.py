"""Offline counter pass for git_baseline.py. Do not include its times in latency samples."""

import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile
import tomllib

# The database exposes total scans, but only this workload's Files and History
# operations matter here. Count rows actually decoded by the Wasm module and
# writes requested by it, including updates that leave a tree row unchanged.
COUNTERS = """
thread_local! {
    static ROWS: std::cell::Cell<[u64; 8]> = const { std::cell::Cell::new([0; 8]) };
}
pub fn take_rows() -> [u64; 8] {
    ROWS.with(|rows| rows.replace([0; 8]))
}
fn count_git_row<T>(write: usize) {
    let group = match std::any::type_name::<T>().rsplit("::").next().unwrap() {
        "FileEntry" | "FileBlob" => 0,
        "Version" => 2,
        "FileTree" => 4,
        "FileRepo" | "FileChange" | "FileChangeset" | "FileBranch"
        | "FileGitObject" | "FileGitRef" | "FileGitBlob" | "NativeRepo" | "NativeWrite" => 6,
        _ => return,
    };
    ROWS.with(|rows| {
        let mut value = rows.get();
        value[group + write] += 1;
        rows.set(value);
    });
}
"""


def build(root):
    """Build private copies. Neither the checkout nor Cargo's registry is patched."""
    global module
    target = root / "target/git-baseline/probe"
    version = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["dependencies"][
        "spacetimedb"]["version"].lstrip("=")
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    sdk, = (cargo / "registry/src").glob(f"*/spacetimedb-{version}")
    with tempfile.TemporaryDirectory(prefix="dar-git-probe-") as tmp:
        work = Path(tmp)
        shutil.copytree(root / "crates/module", work / "crates/module")
        shutil.copytree(sdk, work / "sdk")
        shutil.copy(root / "Cargo.lock", work)
        manifest = (root / "Cargo.toml").read_text()
        manifest = re.sub(r"^(?:default-)?members = .*", "", manifest, flags=re.M)
        manifest = manifest.replace("[workspace]", '[workspace]\nmembers = ["crates/module"]\nexclude = ["sdk"]')
        manifest = manifest.replace("[patch.crates-io]", '[patch.crates-io]\nspacetimedb = { path = "sdk" }')
        (work / "Cargo.toml").write_text(manifest.replace('path = "target/patches/', f'path = "{root}/target/patches/'))

        table = work / "sdk/src/table.rs"
        code = table.read_text()
        for anchor, hook, times in [
            ('let row = bsatn::from_reader(&mut &self.reader)', 'count_git_row::<T>(0);', 2),
            ('buf.serialize_into(&row).unwrap();', 'count_git_row::<T::Row>(1);', 2),
            ('(n_del > 0, point)', 'if n_del > 0 { count_git_row::<Tbl::Row>(1); }', 1),
        ]:
            if code.count(anchor) != times:
                raise RuntimeError(f"Check the SDK probe for {anchor}")
            code = code.replace(anchor, hook + anchor)
        table.write_text(code + COUNTERS)
        for name, anchor in [("backup.rs", "crate::git::git_operation("),
                             ("native_git.rs", "match operation.as_str() {")]:
            service = work / "crates/module/src" / name
            code = service.read_text()
            start = code.index(anchor)
            end = code.index("\n    })", start)
            service.write_text(code[:start] + "spacetimedb::table::take_rows(); let result = " +
                               code[start:end] + ';\nlog::info!("DAR_GIT_ROWS {:?}", spacetimedb::table::take_rows());\nresult' +
                               code[end:])
        subprocess.run(["cargo", "build", "--offline", "--release", "-q", "-j", "2",
                        "-p", "dar-module", "--target", "wasm32-unknown-unknown",
                        "--target-dir", target], cwd=work, check=True)
    module = target / "wasm32-unknown-unknown/release/dar_module.wasm"


def instrument(work, kind, cmd, env):
    events = work / f"{kind}.events"
    if kind != "bare":
        env["DAR_RUST_MODULE"] = str(module)
        # The runtime deliberately clears the Git environment. Trace only its
        # Git children, never the client that holds the HTTP credential.
        wrapper = work / "git"
        wrapper.write_text(f"#!{shutil.which('sh')}\nexport GIT_TRACE2_EVENT={shlex.quote(str(events))}\n"
                           f"exec {shlex.quote(shutil.which('git'))} \"$@\"\n")
        wrapper.chmod(0o700)
        env["PATH"] = str(work) + os.pathsep + env["PATH"]
    else:
        env["GIT_TRACE2_EVENT"] = str(events)
    return ["strace", "-qq", "-f", "--seccomp-bpf", "-e", "trace=fsync,fdatasync,syncfs",
            "-o", work / f"{kind}.sync", *cmd]


def logs(work, kind):
    yield work / f"{kind}.events"
    yield work / f"{kind}.sync"
    if kind != "bare":
        yield from work.glob("lab/spacetime/database/replicas/*/module_logs/*.log")


def begin(work, kind):
    global offsets
    offsets = {p: p.stat().st_size for p in logs(work, kind) if p.exists()}


def end(work, kind, action):
    rows = [0] * 8
    calls = {}
    syncs = processes = 0
    pack_ms = 0
    for path in logs(work, kind):
        with path.open("rb") as stream:
            stream.seek(offsets.get(path, 0))
            for raw in stream:
                if path.suffix == ".sync":
                    syncs += raw.rstrip().endswith(b"= 0")
                elif path.suffix == ".events":
                    event = json.loads(raw)
                    sid = event["sid"]
                    if event["event"] == "start":
                        processes += 1
                    elif event["event"] == "cmd_name":
                        calls[sid] = event["name"]
                    elif event["event"] == "exit" and calls.get(sid) in (
                            "upload-pack", "index-pack", "unpack-objects"):
                        pack_ms += event["t_abs"] * 1000
                elif match := re.search(rb"DAR_GIT_ROWS (\[[0-9, ]+\])", raw):
                    rows = [a + b for a, b in zip(rows, json.loads(match[1]), strict=True)]
    if (not processes and action != "warm-list") or (kind != "bare" and not any(rows)):
        raise RuntimeError(f"Missing counters for {kind}")
    return dict(git=processes, syncs=syncs, pack_ms=round(pack_ms, 2),
                visits=sum(rows[::2]), writes=sum(rows[1::2]), rows=rows)
