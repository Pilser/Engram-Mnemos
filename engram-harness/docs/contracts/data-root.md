# Contract — the data root

**Status:** frozen · **Audience:** harness implementors, operators

Everything an instance must remember across a container recreate lives under **one bind
mount**. Everything that does not live there is lost, silently.

---

## The mount

```
host                                     container
<ENGRAM_HARNESS_DATA_DIR>/<id>/     →    /data/helix
  ├── helix/                               HelixDB files (the graph)
  ├── artifacts/                           CAS, content-addressed: ab/cd/<sha256>
  ├── mnemos-weights.json                  edge weights (spreading activation)
  ├── reranker.json                        reranker model — being deleted upstream
  ├── feedback.jsonl                       reranker training log
  ├── telemetry/                           YYYY-MM-DD.jsonl
  ├── decision-cache.jsonl                 decision cache
  └── .indexes-v2.ok                       index stamp (version + dim)
```

`ENGRAM_HARNESS_DATA_DIR` defaults to `./engram-harness` and **must be canonicalised at
boot**. A relative path that is re-resolved from a different CWD on restart creates a fresh
tree and looks exactly like total data loss. Log the resolved absolute path at startup, or
refuse to start if it cannot be resolved.

## The rule

> Every env var that names a path must be **absolute and under `/data/helix`**.
> Anything left unset resolves relative to the container's **CWD**, which is the image
> layer — not the mount.

This is not theoretical. Five paths default to `./data/helix/...` and ignore
`MNEMOS_DATA_ROOT` entirely:

| Env var | Default | Read at | If unset |
|---|---|---|---|
| `MNEMOS_WEIGHTS_FILE` | `./data/helix/mnemos-weights.json` | `retrieval/src/pipeline.rs:120` | Learned weights written into the image layer, lost on recreate |
| `MNEMOS_FEEDBACK_LOG` | `./data/helix/feedback.jsonl` | `retrieval/src/thresholds.rs:50` | Training data lost |
| `MNEMOS_TELEMETRY_DIR` | `./data/helix/telemetry` | `telemetry/src/lib.rs:177` | Telemetry lost |
| `MNEMOS_RERANKER_MODEL` | `./data/helix/reranker.json` | `retrieval/src/pipeline.rs:132` | Model lost (zombie field, see below) |
| `MNEMOS_DECISION_CACHE_PATH` | **empty = cache disabled** | `decision-gateway/src/gateway.rs:110` | **No cache at all**, not a misplaced file |

### The decision cache is worse than it looks

`crates/mnemos-core/src/config.rs:455` documents *"empty = `$data_root/decision-cache.jsonl`"*.
The implementation does the opposite — empty means `None`, caching **off**. So an unset cache
path is not a missing file; it is every ingest paying the full decision round-trip. This is
part of why ingest is ~11s.

### Weight file vs reranker model

Two different files, two different fates:

| | `EdgeWeights` | `RerankerModel` |
|---|---|---|
| env | `MNEMOS_WEIGHTS_FILE` | `MNEMOS_RERANKER_MODEL` |
| what | 8 spreading-activation scalars, read live at `recall_stimulated.rs:108` | 9-feature linear model |
| verdict | **stays** — load-bearing | **being deleted** — `apply_reranker` has zero call sites |

Inject both. Dropping the reranker path before the deletion lands just moves the file where it
vanishes silently.

## What derives correctly (no injection needed)

| Env var | Derivation |
|---|---|
| `MNEMOS_INDEX_STAMP` | `<data_root>/.indexes-v2.ok` (`boot.rs:125-137`) |
| `MNEMOS_ARTIFACTS_DIR` | `<data_root>/artifacts` when empty (`config.rs:401-407`) |

Pin `MNEMOS_ARTIFACTS_DIR` explicitly anyway — it makes intent readable and survives a
default change.

## Ownership: the failure that looks like an Engram bug

The harness creates the host directory. The container process writes to it. If their uids
disagree, nothing fails at boot:

```rust
// crates/mnemos-app/src/boot.rs:203-218 — best-effort
if !std::path::Path::new(root).exists() {
    if let Err(error) = std::fs::create_dir_all(root) {
        eprintln!("engram: warning: cannot create data root {root}: {error}");
    }
}
```

and the weight persist swallows its error entirely:

```rust
// crates/mnemos-retrieval/src/pipeline.rs:288-293
if std::fs::write(&tmp, json).is_ok() {
    let _ = std::fs::rename(&tmp, &path);
}
```

So the failure mode is: **container boots, `/health` green, storage opens**, then the first
`attach` or `reward` silently fails to persist. It reads as an Engram fault. It is a
permission fault.

### What `ensure_data_root` does and does not do

| Does | Does not |
|---|---|
| Create `MNEMOS_DATA_ROOT` itself, if missing | Create `artifacts/`, `telemetry/`, or the parent of any file |
| Only when backend is `EmbeddedDisk` | Refuse to start on failure — it warns and continues |
| One level (`create_dir_all`) | Anything for memory/object/http backends (returns early) |

Those other dirs are created on first write by their own code paths — which means every one of
them is a first-write failure if the mount is read-only.

### Therefore the create path must

```text
1. resolve <ENGRAM_HARNESS_DATA_DIR>/<id> to an absolute path
2. mkdir -p  (harness owns this, never the container)
3. chown -R <runtime_uid>:<runtime_gid>
4. verify writable by that uid          ← fail HERE, loudly, with the path
5. only then create the container
```

Step 4 is the one that matters. It turns "healthy container that cannot persist" into one
`500` at create time naming the directory and the uid.

### Runtime uid

Nothing in the Engram repo pins a uid — there is no Dockerfile; the image is built
out-of-tree. So the harness:

- **reads** `config.user` from `inspect_image` once at boot and caches it;
- **prefers** `ENGRAM_HARNESS_RUNTIME_UID` / `_GID` when set, for air-gapped hosts where
  inspecting images is undesirable;
- **falls back** to mode `0777` only if the `chown` gets `EPERM`, and logs it as a warning.

`edu-harness` needed that fallback after their engine died with
`telemetry spool error: create /var/ae/spool: Permission denied`
(`crates/eduh-runtime-kiri/src/cells.rs:193-216`).

## Single writer

HelixDB invalidates an older handle when the same disk path opens twice. **One process per
data root, always.** Consequence for the supervisor:

- A create refuses if any container for that id exists, running or stopped-with-live-data.
- A restart is `stop → confirm exit → start`. Never start into a live root.
- Two instances never share a mount. Paths are keyed by id only — never by anything that can
  be empty or defaulted.

## Survival matrix

| Event | Data root | Container | Survives |
|---|---|---|---|
| Container stop/start | kept | recreated | Everything under the mount |
| Container recreate (image upgrade) | kept | new | Everything **if** all five paths are pinned |
| Harness restart | kept | untouched | Everything — the registry is on disk |
| Host reboot | kept | restarted | Everything |
| `DELETE` with `purge=false` | **kept** | removed | Data survives for a re-create |
| `DELETE` with `purge=true` | **deleted** | removed | Nothing — explicit and irreversible |

`purge=true` requires a confirmation field (`{"confirm": "<id>"}`), because it is the only
destructive operation in the system.
