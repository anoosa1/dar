# Git storage baseline

The first run on 2026-12-16 preceded the [native repository pilot](storage-transition.md).
The [complete results](git-baseline.csv) include write bytes, Git process and flush
counts, pack time and row operations for every workload.

## Elapsed time

Each cell gives the median and p95 in milliseconds over 20 rounds. The p95 is the
19th sorted observation. Dar used Folder History. Bare Git used `git http-backend`.
The 2,100-file run exercises bare Git alone because tracked folders stop at 2,000.

| Operation | Bare 100 | Dar 100 | Bare 1,500 | Dar 1,500 | Bare 2,100 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Bulk import | 55.31 / 60.75 | 1070.51 / 1096.10 | 62.41 / 68.20 | 14516.54 / 14622.22 | 66.79 / 72.76 |
| Cold clone | 58.97 / 63.83 | 312.77 / 318.91 | 114.05 / 119.35 | 5124.92 / 5363.89 | 134.18 / 139.30 |
| Warm clone | 56.46 / 61.41 | 51.55 / 55.85 | 114.66 / 122.38 | 160.62 / 166.85 | 136.90 / 142.25 |
| No-op fetch | 27.96 / 28.58 | 23.20 / 23.77 | 28.84 / 29.91 | 25.85 / 26.65 | 29.21 / 29.59 |
| One-file push | 37.68 / 38.46 | 101.91 / 107.53 | 40.03 / 40.22 | 185.79 / 211.94 | 41.26 / 41.91 |
| Repository list | 2.41 / 2.55 | 17.33 / 17.92 | 2.46 / 2.59 | 53.72 / 54.74 | 2.45 / 2.59 |
| Tree listing | 2.61 / 2.73 | 11.53 / 11.81 | 3.72 / 3.92 | 37.48 / 39.49 | 4.16 / 4.34 |
| Web merge | 11.17 / 11.58 | 60.48 / 62.83 | 13.40 / 15.09 | 105.32 / 109.06 | 14.36 / 14.88 |

## What the server did

- A one-file push visited 742 rows at 100 files and 10,542 at 1,500. At both sizes
  it inserted one version, [updated that version](../crates/module/src/history.rs)
  and updated every tree row. [The push handler](../crates/module/src/git.rs)
  scans the live folder during planning and again when applying the commit.
- At 1,500 files a repository list visited 7,515 rows, including 3,002 version
  reads. A tree listing visited six. The list computes dirty status and walks
  changesets to total the sizes of distinct versions.
- Rebuilding the missing cache started 1,515 Git processes at 1,500 files.
  The warm clone started four. The [exporter](../crates/runtime/src/git.rs) calls
  Git for each missing blob.
- During the separate 1,500-file Dar import trace, `index-pack` took 20 ms of
  15,298 ms. The server processes made 3,332 flush calls. The
  [blob store](../crates/runtime/src/blobs.rs) flushes each new file and its directory.

## G1 follow-up

The driver now repeats Dar's repository list as `warm-list`. This extra observation
is separate from the original eight operations in the CSV. With the summary cache,
the first Folder History list still visited 515 rows at 100 files and 7,515 at
1,500. Each repeat visited eight rows, read no versions or history trees, made no
row writes and started no Git processes. The counter run checks that the two
listings agree.

## G3 native pilot

On 2026-12-17 the isolated pilot completed all nine operations at each size
over 20 rounds. The [native results](git-native.csv) include a separate counter
trace. Times below are median / p95 in milliseconds.

| Operation | Native 100 | Native 1,500 | Native 2,100 |
| --- | ---: | ---: | ---: |
| Bulk import | 95.46 / 104.85 | 104.17 / 109.98 | 104.68 / 116.31 |
| Cold clone | 57.09 / 64.38 | 112.17 / 122.01 | 137.56 / 144.50 |
| Warm clone | 55.15 / 59.86 | 110.51 / 114.06 | 136.82 / 139.20 |
| No-op fetch | 27.97 / 28.64 | 29.26 / 29.71 | 29.58 / 30.90 |
| One-file push | 94.30 / 100.63 | 104.30 / 109.65 | 103.66 / 111.95 |
| Repository list | 17.49 / 17.81 | 19.62 / 20.01 | 20.48 / 20.93 |
| Repeat list | 5.59 / 5.91 | 5.65 / 6.03 | 5.70 / 5.94 |
| Tree listing | 12.70 / 13.08 | 23.69 / 24.51 | 29.40 / 31.69 |
| Web merge | 111.88 / 117.89 | 120.16 / 125.12 | 118.90 / 127.06 |

Median one-file push time fell 7.5% at 100 files and 43.9% at 1,500 compared
with Folder History. Each push visited 19 measured rows and wrote four Git
records. No measured operation read or wrote a Files version or history tree.
Repeat listings visited five rows and ran one Git process to verify current
refs. The 2,100-file run also verified both edits after merging and fetching.

Web merges took longer at both baseline sizes. At 100 files the median rose
from 60.48 to 111.88 ms, and at 1,500 from 105.32 to 120.16 ms. No-op fetches
also took 3–5 ms longer. These measurements cover short, synthetic histories
on loopback. A ref rewrite, deletion or reuse of old objects can require a full
Git reachability walk for quota accounting.

## Method

The [driver](../tests/git_baseline.py) alternates server order on the same temporary
filesystem over loopback HTTP. Each pair uses the same Git commits, with one 65-byte
text file per path, then independent one-file edits on main and a topic branch.
Each size starts a fresh [Dar instance](../tests/examples/git_baseline.rs) and
database in every round. Setup, the topic push and opening the PR are outside
the timers. For the original baseline we repeated six rounds that overlapped with
tracing and used only the replacements. The native run used the same fixture and
its own 20 rounds, with no concurrent builds, acceptance suites or tracing.

Cold clone moves aside only Dar's disposable Folder History cache. For bare and
native Git the driver asks Linux to evict the repository's object pages. Neither
empties the host page cache. Both clones include checkout and verify the tip and
file count. The driver
fetches after the web merge and checks the new tip and both edits. The bare HTTP
controls for list, tree and merge run ref listing, `ls-tree` and a two-parent merge
with a checked ref update. They omit Dar's permissions, metadata and tracker.

The timed run samples Linux `/proc/<pid>/io` write bytes for the servers, including
SpacetimeDB and reaped children. These include filesystem and background activity.
The [separate counter run](../tests/git_counters.py) counts successful `fsync`,
`fdatasync` and `syncfs` calls with strace. Git Trace2 counts server Git processes
and sums time in `upload-pack`, `index-pack` and `unpack-objects` as `pack_ms`.
Compare that with `traced_ms` in the same row. The remainder includes client work,
HTTP, other Git commands and Dar bookkeeping. Tracing adds overhead.

The counter run builds temporary copies of the module and pinned SDK. It counts
rows decoded inside Git operations and insert, update and primary-key delete calls,
including unchanged updates. The CSV separates Files entries and blobs, versions,
trees, and other Folder History and Git records, including native repository
and pending-write records. These counts exclude auth and
tracker tables. Production builds contain no probes.

## Reproduce

Linux on a Ryzen 7 3700X, Git 2.55.0, SpacetimeDB 2.14.1, Dar's fast profile.
Use the [development shell](testing.md) with Python 3.11+ and strace available.
Run the commands sequentially on an otherwise idle machine.

```sh
cargo xtask build
cargo build --profile fast -p dar-acceptance --example git_baseline
python3 -B tests/git_baseline.py --runs 20 > target/git-times.jsonl
python3 -B tests/git_baseline.py --counters > target/git-counts.jsonl
python3 -B tests/git_baseline.py --report target/git-times.jsonl target/git-counts.jsonl
python3 -B tests/git_baseline.py --native --runs 20 > target/native-times.jsonl
python3 -B tests/git_baseline.py --native --counters > target/native-counts.jsonl
python3 -B tests/git_baseline.py --report target/native-times.jsonl target/native-counts.jsonl
```
