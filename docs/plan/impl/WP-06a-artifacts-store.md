# WP-06a — Artifacts: store & register

**Wave:** B · **Owns:** `crates/mnemos-artifacts/**` (new crate), `Cargo.toml` (workspace) · **Depends on:** WP-01, WP-02, WP-03

**Produces:** CAS on disk, content-addressed, dedupe by sha256; `Artifact` node + registration

**Split from WP-06.** WP-06 was one doc covering storage, search, and the HTTP download
route. That is roughly 800 lines and two rounds of agent work. This half is the storage
layer and the write path; WP-06b is `find` and `GET /artifact/<id>`.

---

## Mission

Files live on the filesystem, content-addressed. The graph holds metadata only. Registering
the same file twice yields one CAS file and one node — and costs zero provider calls the
second time.

## Non-negotiables

1. **No bytes, no base64, no extracted text in HelixDB.** Ever.
2. **Bytes durable before the node exists.** A node must never point at missing bytes.
3. **Path derived from a hex-validated hash**, never from user input.
4. **`sha256` is immutable.** A changed file is a new artifact + `Supersedes`.
5. **Caption/ord live on the `AttachedTo` edge**, not on the artifact — the same file can be
   "Figure 1" in one chunk and "Figure A" in another, and dedupe must not erase either.

## ADD — workspace crate

`Cargo.toml` (workspace members + `[workspace.dependencies]`):

```toml
    "crates/mnemos-artifacts",
```

```toml
mnemos-artifacts = { path = "crates/mnemos-artifacts" }
```

`crates/mnemos-artifacts/Cargo.toml` — dependencies: `mnemos-core`, `mnemos-storage`,
`mnemos-telemetry`, `mnemos-embedding-trait`, `helix-db`, `serde`, `serde_json`, `tokio`,
`chrono`, `sha2 = "0.11"`. `[lints] workspace = true`.

> **Dependency reality (verified in `Cargo.lock`):** `sha2` is present at **0.11.0** — pin
> that, or adding `0.10` pulls a second copy. `hex` is **absent**: write the 12-line encoder
> instead. `mime_guess` is **absent**: use a small extension match table, since `kind` only
> needs the six buckets.

## ADD — the CAS

```rust
pub struct Cas { root: PathBuf }

impl Cas {
    /// `root/ab/cd/<sha256>` — derived ONLY from a hex-validated hash.
    pub fn path_for(&self, sha256: &str) -> Option<PathBuf>;
    pub async fn store_from_path(&self, src: &Path) -> Result<StoredFile>;
    pub async fn store_from_bytes(&self, bytes: &[u8]) -> Result<StoredFile>;
    pub async fn open(&self, sha256: &str) -> Result<tokio::fs::File>;
    pub fn scan(&self) -> Result<Vec<String>>;
}

pub struct StoredFile { pub sha256: String, pub size_bytes: i64, pub existed: bool }
```

`path_for` rejects: wrong length, non-hex, anything that is not `[0-9a-fA-F]{64}`. That
single check is what makes `../` and NUL impossible — the path is never built from user text.

Write protocol, in this order:

```text
1. create_dir_all(root/{tmp,ab,cd})
2. read src in 64 KiB chunks -> sha256.update(chunk) + write to tmp/<uuid>
3. file.sync_all().await                       ← durability before anything references it
4. path = path_for(hex(sha))
5. if path.exists(): remove tmp; return { existed: true }
6. tokio::fs::rename(tmp, path)                ← atomic; tmp must be inside root
```

`tmp` **must** live under `root`, or the rename crosses a filesystem and fails with `EXDEV`.
Assert this in a test.

## ADD — registration

```rust
pub struct RegisterRequest {
    pub path: Option<PathBuf>,      // server-side copy -> storage=cas
    pub bytes: Option<Vec<u8>>,     // small inline upload -> storage=cas
    pub link_url: Option<String>,   // storage=url
    pub link_path: Option<PathBuf>, // storage=file (needs allow_external)
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub kind: String,
    pub domain: String,
    pub attach_to: Vec<u64>,        // engram ids
    pub supersedes: Option<u64>,
    pub caption: String,
}

pub struct RegisterOutcome { pub artifact_id: u64, pub deduped: bool }
```

Order of operations — this **is** the crash invariant:

```text
1. hash + store bytes                          (skip for link-only)
2. dedupe: get_artifact_by_sha(sha) -> exists? link & return, deduped=true
3. embed(title + description + tags)           <- exactly ONE vector
4. create Artifact node
5. link: InDomain, AttachedTo*(caption), MENTIONS?, SUPERSEDES?
```

Step 2 **before** step 3: a dedupe hit must cost zero provider calls.

`storage=file` validation:

```rust
fn validate_external(path: &Path, cfg: &ArtifactsConfig) -> Result<PathBuf> {
    if !cfg.allow_external { return Err(/* name the env var */); }
    let canon = path.canonicalize()?;            // resolves symlinks
    let ok = cfg.roots.iter().any(|r| {
        Path::new(r).canonicalize().map(|root| canon.starts_with(&root)).unwrap_or(false)
    });
    if !ok { return Err(/* name the path and the roots */); }
    Ok(canon)
}
```

`kind` defaults from the extension via the match table when the caller omits it. Never fail
on an unknown extension — `other`.

## ADD — queries

Each label/property needs its own `#[query]` fn. Every one needs `let _ = &param;`.

```rust
create_artifact(/* all fields */);
get_artifact(artifact_id);
get_artifact_by_sha(sha256);              // id or empty
list_artifacts_for_engram(engram_id);     // AttachedTo reverse
connect_attached_to(artifact_id, engram_id, caption, ord);
drop_attached_to(artifact_id, engram_id);
connect_in_domain(artifact_id, domain);
connect_mentions(artifact_id, concept_id);
connect_supersedes(new_id, old_id);
delete_artifact_node(artifact_id);
count_artifacts_by_sha(sha256);
```

`Artifact` properties (from WP-01): `sha256`, `storage`, `locator`, `size_bytes`, `mime`,
`kind`, `title`, `description`, `tags`, `document_id`, `domain`, `embedding`, `created_at`,
`source_uri`.

## DO NOT

- Store extracted text on `Artifact`. Chunks are Engrams (WP-09).
- Parse the file in `attach`. Hashing is the only read.
- Embed per chunk. One vector per artifact.
- Delete bytes on forget without a refcount.
- Let `locator` hold a user-supplied relative path for `storage=cas`.
- Add a dependency beyond `sha2`.

## Tests

**Pure:**
1. `path_for` rejects `../`, 63/65 chars, non-hex; uppercases normalize.
2. Filename sanitizer strips `"`, CR, LF; percent-encodes non-ASCII.

**Filesystem (tempdir):**
3. `store_from_bytes` twice with identical bytes → one file, second `existed: true`.
4. `tmp` is inside `root` (the EXDEV guard).
5. Store bytes, do not create a node → `scan()` finds the file, so `gc` can reclaim it.

**With a counting mock embedder:**
6. Register the same file twice → one node, second `deduped: true`, **zero** embedding calls.

## Acceptance

- [ ] dedupe works and costs no provider call
- [ ] bytes-before-node holds under simulated crash
- [ ] no bytes/base64 in any node property
- [ ] `storage=file` refuses outside the allow-list

## Handoff note

_Not started._
