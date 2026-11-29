# Wrapper Vision — Spawning Many Engram Containers

**Vision only.** No API schemas, no code, no implementation plan. This describes the shape
of the idea and the decisions it forces, so the idea can be evaluated before anyone commits
to building it.

---

## The picture

One wrapper process owns a set of Engram containers. Each is an independent memory store
with its own data root, its own socket, and its own identity. The wrapper does not merge
them.

```text
wrapper
 ├── instance "engram-a1b2"   project: alpha      data: /data/alpha
 ├── instance "engram-c3d4"   project: beta       data: /data/beta
 └── instance "engram-e5f6"   project: research   data: /data/research
```

Each instance is the same binary, the same image, the same config schema — differing only in
the environment the wrapper injects.

## What "spawn" means

The wrapper would, per instance:

1. **Decide identity.** A slug matching `[a-z0-9-]{1,32}` (Engram validates this). This id
   appears in three places and all three must agree:
   - `MNEMOS_INSTANCE_ID` (so Engram sends `X-Engram-Instance`)
   - the wrapper-side socket the container dials for providers
   - the control-plane path that reaches the container

2. **Prepare mounts.** Three things per container:
   - a **data root** for the graph and artifacts
   - an **inbound socket** (Engram listens) — so a caller reaches this instance directly
   - an **outbound socket** (Engram dials for providers) — so this instance has an identity
     the wrapper trusts

3. **Set the environment.** The whole point of the wrapper is that these are decided in one
   place, not hand-written in a compose file:

   ```text
   MNEMOS_INSTANCE_ID=engram-a1b2
   MNEMOS_DATA_ROOT=/data/engram-a1b2
   MNEMOS_UNIX_SOCKET=/run/engram/engram-a1b2.sock
   MNEMOS_TCP_ENABLED=0
   MNEMOS_SOCKET=/run/engram/engram-a1b2.sock
   MNEMOS_DECISION_BASE_URL=http+unix:///run/wrap/engram-a1b2.sock
   OPENAI_BASE_URL=http+unix:///run/wrap/engram-a1b2.sock
   EMBEDDING_BASE_URL=http+unix:///run/wrap/engram-a1b2.sock
   ```

   Note what is **absent**: no `TYPESAFE_API_KEY`, no `OPENAI_API_KEY`. Those live only in
   the wrapper.

4. **Start and watch.** Report health, surface `status`, and either restart or report (see
   the open question about lifecycle ownership).

## Why the sockets are per-instance

This is the subtle part and the reason it works at all.

The Engram side sends `X-Engram-Instance`, but a header is caller-supplied — any container
could claim another's id. The **socket path** is chosen by the mount, so identity is decided
by whoever configured the volume, not by the process. `SO_PEERCRED` backs it up in the
kernel.

Consequence: **one socket per instance is the design**, not an optimisation. A single shared
socket would force the wrapper to trust the header, which is exactly what the Engram-side
spec says not to do.

## What the operator gets

- **One place to add/remove an instance.** Not five compose files.
- **One place to see cost.** The wrapper already attributes usage per instance for its own
  budget enforcement; surfacing it is nearly free.
- **One place to change a model.** Swap the model for one instance without touching it.
- **Isolation by construction.** Instances cannot see each other's memory because they share
  no storage and no process.

## What it deliberately does not do

- **No cross-instance search.** If someone wants "search all my memories", that is a
  federation feature with its own design; it is not a wrapper concern.
- **No migration between instances.** Moving a data root is a filesystem operation.
- **No shared cache.** Each instance has its own decision cache in its own data root. A
  shared cache would leak one project's state into another's decisions.

## Decisions this idea forces (unresolved)

| Question | Why it matters |
|---|---|
| **Who owns restart?** | Engram has a single-writer rule per data root. An over-eager supervisor that starts a second process on the same root corrupts it. Safer: report only, let the operator restart. |
| **One volume or many?** | One volume with subdirectories is easy to back up; per-instance volumes isolate blast radius. |
| **Docker API trust model** | The Docker socket is root-equivalent. If the wrapper holds it, compromising the wrapper compromises the host. This is the biggest risk in the whole design. |
| **How many is too many?** | Each instance holds its own vector index and decision cache in memory. Ten instances on a small host is a different proposition from three. |
| **Identity minting** | Who chooses the slug — operator, or derived from something stable (a project name)? Derived ids are easier to re-find; operator-chosen ids are easier to reason about. |

## Non-goal worth stating twice

The wrapper must remain **optional**. A single Engram container with a plain TCP port and a
provider key works today and must keep working. If the wrapper becomes required, every
deployment inherits its risk surface — and its risk surface includes the Docker socket.
