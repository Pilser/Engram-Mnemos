# Wrapper Vision — The Control Interface

**Vision only.** No route table, no schemas, no code. This describes what "expose each
Engram's internal UI/control surface through the wrapper" should feel like, and what it must
not become.

---

## The problem

An Engram container already has a real control surface. It exposes:

| Surface | What it is |
|---|---|
| `GET /status` | storage, learning, decisions, indexes, transport, degradation |
| `GET /stats` | counts |
| `GET /health` | liveness (DB-free) |
| `POST /cli` | the full command surface as JSON |
| `/mcp`, `/mcp/tools`, `/mcp/cli` | the three MCP surfaces |
| `GET /telemetry*` | events, counters, weights, files |
| `GET /artifact/<id>` | file bytes |
| `GET /tools` | machine-readable catalog |

That is already "the internal UI". It does not need to be reimplemented — it needs to be
**reachable** when the container has no published port.

## The shape

One endpoint on the wrapper. A path segment selects the instance. Everything after it is
passed through untouched.

```text
wrapper:8787/instances/<instance-id>/<anything>
                          └────┬────┘ └─────┬─────┘
                     which Engram    its own surface, verbatim
```

So:

```text
GET  /instances/engram-a1b2/status            → that instance's status JSON
GET  /instances/engram-a1b2/telemetry/counters
POST /instances/engram-a1b2/cli   {"command":"recall","query":"..."}
GET  /instances/engram-a1b2/artifact/128      → bytes, streamed
GET  /instances                              → the list, with liveness
```

Why pass-through rather than a new API:

- **Zero duplication.** Engram's routes are the contract. If the wrapper re-implemented
  `/status`, the two would drift within a release.
- **Zero new concepts for an agent.** An agent that already knows `POST /cli` or
  `GET /artifact/<id>` only needs to prepend a prefix.
- **Nothing to learn twice.** New Engram routes appear through the wrapper automatically.

## What the wrapper adds around the pass-through

Three things, and only three:

1. **Routing.** Path prefix → container socket. That is the feature.
2. **Aggregation on the list.** `GET /instances` returns liveness and a one-line summary per
   instance, so an operator does not poll N endpoints to see which is healthy.
3. **Policy on the edges.** Auth, and refusal (instance unknown, container down, budget
   exhausted). Refusals must be explicit and named, never a generic 500.

## Aggregation should be honest

`GET /instances` should report what it knows and mark what it does not:

```text
[{ "id": "engram-a1b2", "up": true,  "status_age_ms": 1200, "degraded": false },
 { "id": "engram-c3d4", "up": false, "status_age_ms": null, "degraded": null,
   "error": "socket /run/engram/engram-c3d4.sock refused" }]
```

Two rules:

- **Never fabricate a healthy status.** If the socket refuses, say so and say why. A
  control plane that shows green because it could not reach anything is worse than none.
- **Cache, do not stampede.** Read cached status refreshed in the background; a UI that
  polls 10 instances every second must not become 10 requests per second per user.

## The two sockets, again

Worth restating because it is the crux:

| Socket | Direction | Who listens | Who dials |
|---|---|---|---|
| Provider socket | outbound | **wrapper** | Engram |
| Control socket | inbound | **Engram** | wrapper (on behalf of an operator) |

They are different sockets with different trust. The provider socket must **only** accept
provider-shaped paths (`/v1/systemone`, `/v1/models`, `/v1/chat/completions`,
`/v1/embeddings`). The control socket accepts the whole Engram surface. Mixing them would
let an Engram container reach another Engram's control surface by dialling its own provider
socket — a lateral movement path that the split exists to prevent.

## Auth

The control plane is more sensitive than the provider proxy, because `/cli` can write and
`/artifact` can read files. Minimum:

- **A separate credential from the provider proxy.** An operator token is not a provider key.
- **Per-instance scoping.** Reaching instance A should not imply reaching instance B if the
  deployment distinguishes them.
- **Engram keeps its own `MNEMOS_MCP_TOKEN`.** The wrapper must pass `Authorization` through
  untouched, not strip and replace it. Two layers, each able to refuse.

## What this is not

- **Not a dashboard.** A UI can be built *on* this; the wrapper serves the API, not HTML.
- **Not a shell.** `/cli` is already a JSON command surface; do not add a `sh -c` route. The
  temptation will be strong and it is a remote-code-execution feature, not a convenience.
- **Not a fan-out writer.** No "ingest into all instances" route. Cross-instance writes are
  a federation design with consistency questions; they do not belong here.
- **Not an MCP aggregator.** Do not merge five instances' tools into one tool list; an agent
  that wants a specific memory should say which one.

## Open questions

1. **Instance discovery for clients.** Does a client hardcode `/instances/<id>/…`, or ask
   `GET /instances` first? The latter is more flexible and one extra round trip.
2. **Should the list include a memory summary?** "3 481 engrams, 41 artifacts" is useful but
   costs a `/stats` per instance. Cached, it is cheap; live, it is N calls.
3. **Do artifact bytes stream through the wrapper, or redirect?** Streaming keeps one
   address; a redirect is cheaper but leaks an internal path.
4. **Where does the control plane live?** TCP on localhost, its own Unix socket, or both?
   A control socket has better default permissions and no port to expose.
5. **What happens to in-flight control calls when an instance restarts?** Fail them
   explicitly; do not silently retry a `POST /cli` that might have already applied.
