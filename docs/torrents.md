# Torrents

Torrents is an optional built-in BitTorrent app (`/torrents`, [mockup](spacetimedb/torrents-mock.html)) in Dar's full-canvas frame, powered by an embedded pure-Rust `librqbit` engine inside `dar-runtime`. Transfers download into isolated staging and commit completed files directly into **Dar Files** (`file_entries` + immutable content-addressed `blobs/`) without duplicating disk usage while seeding. Administrators can disable the app instance-wide in Administration → Apps (returning HTTP `404` on `/api/v1/torrents/*`).

## Storage pipeline (staging → Dar Files)

Dar's content-addressed blobs (`<DAR_ROOT>/blobs/<sha256>`) are strictly immutable and deduplicated across accounts and versions. The custom `DarStagingStorage` backend preserves that invariant:

- **Isolated staging:** active pieces download into `<DAR_ROOT>/torrents/<account-id>/<torrent-id>/` on the same filesystem as `blobs/`, with a bounded LRU open file-descriptor pool (paired with `LimitNOFILE = 65536` in `nix/module.nix`) so multi-thousand-file torrents never hit `EMFILE`.
- **Incremental zero-copy commit:** as each selected file finishes piece verification, a bounded SHA-256 worker pool hashes and commits it immediately to Dar Files (chunked in batches per SpacetimeDB transaction) so completed files appear in Files while the rest keep downloading.
- **Snapshot safety:** while holding the staging lock, Dar closes the writable handle and snapshots the completed file in `uploads/` by reflink or hard link. Workers hash the snapshot. Further writes must detach from a shared inode first. Restart recovery clears abandoned snapshots.
- **Publication:** each batch rechecks the account, app, torrent revision, selection, destination and available quota. Only committed Files entries appear in the desktop feed. Staging stays private.
- With Quota guard enabled, adding, resuming, expanding a selection or resolving a magnet checks the remaining bytes of all active selections for that account. Pausing frees the estimate. Published files already count toward usage. Each publication enforces the actual Files quota even with the guard disabled.
- Dar checks free disk space for outstanding writes across active jobs. This estimate allows for sparse files and shrinks as pieces arrive. A failed snapshot gets three retries with increasing delays. If storage stays unavailable, Dar keeps the staged files and reports `storageUnavailable`. Fix the storage problem and resume. Files already published keep their IDs.
- Startup applies the latest selection after resolving metadata. If the engine is still verifying existing pieces and cannot switch files, Dar requeues the transfer with that selection and keeps the staged data.
- Removing a torrent with `deleteFiles=true` moves its published entries to Deleted files.

## Safety & private torrents

- **BEP-27 private torrents:** torrents marked `private` disable DHT, PEX and LSD strictly and announce only to their declared trackers.
- **SSRF guard:** tracker and peer endpoints targeting loopback, link-local or RFC1918 private networks are blocked by default.
- **Concurrency & scope:** every torrent is owned by one Dar account; mutations require `If-Match: "\"torrents:<rev>\""` optimistic revision checks and CSRF validation. Credentials and tracker passkeys never enter logs, Git or the Nix store.

## Scale & zero-lag file tree

- **Limits:** single files up to **128 GiB** (shared across Files, WebDAV and nginx), up to **20,000 files** per torrent, **32** folder depth levels, and **32 MiB** `.torrent` metainfo uploads.
- **Compact persistence:** the immutable parsed file manifest is stored once as a blob (`manifest_blob_id`); selection and high-priority sets are stored as RLE specs (`"all"`, `"none"`, `"0-11,15,20-400"`) on the `torrents` row, with `torrent_committed_files` recording committed file entries incrementally.
- **Virtualized UI (`crates/client/src/torrents/`):** a pure-Rust DFS folder index (`TorrentTreeIndex`) stores contiguous `[dfs_start..dfs_end]` slices per folder for sub-millisecond tri-state folder toggles, `Only` subtree isolation, category filtering, multi-token + `!exclude` search with `<mark>` highlights, and Shift+Click range selection over a fixed-height (`34px` desktop / `44px` phone) virtualized viewport. Selection edits batch locally and commit in one `PATCH /api/v1/torrents/:id/files`.

## API (`/api/v1/torrents`, browser sessions)

- `GET /api/v1/torrents` — list account torrents, global bandwidth/engine stats and account quota.
- `POST /api/v1/torrents/parse` — parse a multipart `.torrent` upload (up to 32 MiB) into a compact `(dirs, files)` preview without starting a transfer.
- `POST /api/v1/torrents` — add a magnet URI (JSON) or `.torrent` upload (`FormData` with `file` + JSON `options`).
- `GET /api/v1/torrents/:id`, `GET /api/v1/torrents/:id/files` — inspect trackers, peers and per-file progress/committed entries.
- `PATCH /api/v1/torrents/:id`, `PATCH /api/v1/torrents/:id/files` (`If-Match`) — update limits/sequential mode or commit a batched `(selectedSpec, highPrioritySpec)` change.
- `POST /api/v1/torrents/:id/{pause,resume,recheck}`, `DELETE /api/v1/torrents/:id?deleteFiles=true|false` (`If-Match`), `POST /api/v1/torrents/bulk`, `POST /api/v1/torrents/alt-speed`.
- `WS /api/v1/torrents/live` — streams `{type:"snapshot", global, torrents, history}` and sparse `{type:"fileDeltas", torrentId, deltas}` only for the client-subscribed torrent (`{"subscribeFiles": "<id>" | null}`).

## NixOS configuration

The [NixOS module](../nix/module.nix) exposes these settings under `services.dar.torrents`.

- `enable` defaults to true. Set it to false to stop BitTorrent networking while keeping the list available.
- `listenPort` defaults to 51413. The firewall stays closed unless you set `openFirewall = true`. Opening the firewall requires a fixed port and permits incoming TCP and UDP.
- `bindAddress` selects the incoming listener's IPv4 or IPv6 address. `bindInterface` binds peer traffic to a network interface such as `wg0`, grants the service `CAP_NET_RAW` and limits any Dar peer firewall rule to that interface.
- `enableDht` defaults to true, `allowPrivateTrackers` to false and `maxActiveDownloads` to 4.
- `globalDownLimitKib` and `globalUpLimitKib` cap each account at up to 10,000,000 KiB/s. Both default to 0 for unlimited transfers.
