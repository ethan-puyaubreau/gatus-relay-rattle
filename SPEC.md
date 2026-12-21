# gatus-relay-rattle — specification (draft 3, target v0.1.0)

Name: the tool is **gatus-relay**; the repository is **`gatus-relay-rattle`** under the `ethan-puyaubreau`
account. The `-rattle` suffix keeps the door open to a sibling implementation in another language in its own
repository, and signals that Rattle is an experimental language: the point is also to see what building a
real, useful tool in it looks like. Status: **implemented, and partly proved (section 12).**
Section 15 lists what was settled along the way.

## 1. Purpose

A small daemon, written in [Rattle](https://github.com/anthropics/rattle), that sits between
[Gatus](https://github.com/TwiN/gatus) and Telegram and turns a stream of per-endpoint alerts into
**one Telegram message per incident**:

- correlates failures through a declared dependency graph (12 alerts become "root cause: X, 11 impacted");
- edits that message in place when things recover, instead of sending a second one;
- mutes flapping endpoints;
- survives restarts and Telegram outages without losing or duplicating anything.

It is the tool the author runs in production on his own Gatus. The public repository is the source of
the deployed artifact: what is demonstrated is what is used.

**The repository is generic.** It contains no endpoint name, hostname, address or topology of the
author's infrastructure. Endpoints and their dependencies are declared only in a `relay.conf` that
lives on the host (and in a private folder), never in the repository (section 16).

### Non-goals for v0.1.0

Escalation/re-pings, daily digest, quiet hours, acknowledge buttons (needs inbound Telegram),
multiple chats or providers, a UI, Prometheus metrics, reading Gatus' API or database, TLS in
Rattle, timezone handling (all times UTC), a dead-man's-switch for the host running Gatus itself.

## 2. Architecture

```
 Gatus (container)                          one Docker host
   │  POST /v1/event  (plain HTTP, bearer)
   ▼
 gatus-relay (Rattle, static x86-64, FROM scratch)
   │  POST /sendMessage | /editMessageText   (plain HTTP, internal network only)
   ▼
 caddy (adds /bot<TOKEN> to the path, terminates TLS)
   │  HTTPS
   ▼
 api.telegram.org
```

- Only Caddy knows the bot token. The relay never sees it.
- Gatus, relay and Caddy share one internal Docker network `gatus-net`; no port is published except
  Gatus' existing UI route.
- Plain-HTTP hops never leave the host's Docker network.

Design rule: **pure core, thin I/O shell, one thread.** The shell is a single loop (non-blocking accept, a
synchronous Telegram call with timeouts, a 25 ms sleep), which keeps the core free of locks.
The core is a total function
`step(state, input, now) -> (state', effects)`; the shell parses bytes into `input`, performs
`effects`, and persists `state'`. All v0.1.0 proofs target the core (section 12).

## 3. Gatus integration

### 3.1 Alert provider (Gatus side)

```yaml
alerting:
  custom:
    url: "http://relay:8080/v1/event"
    method: "POST"
    headers:
      Authorization: "Bearer ${RELAY_TOKEN}"
    body: |
      [ALERT_TRIGGERED_OR_RESOLVED]
      [ENDPOINT_GROUP]
      [ENDPOINT_NAME]
      [ENDPOINT_URL]
      [RESULT_ERRORS]
    default-alert:
      failure-threshold: 3
      success-threshold: 2
      send-on-resolved: true
```

Each monitored endpoint switches `- type: telegram` to `- type: custom`. The only endpoint that keeps
a **direct** `telegram` alert is the self-check of the relay (3.3).

### 3.2 Wire format

`POST /v1/event`, `Authorization: Bearer <RELAY_TOKEN>`, body = exactly five fields separated by `\n`:

| # | field | value |
|---|-------|-------|
| 1 | state | `TRIGGERED` or `RESOLVED` (anything else → 400) |
| 2 | group | may be empty |
| 3 | name  | non-empty |
| 4 | url   | may be empty |
| 5 | errors | **everything after the 4th `\n`** (may be empty, may contain newlines) |

Endpoint key = `group + "/" + name`. Fields 2–4 come from Gatus config and are trusted to contain no
newline; field 5 comes from probed services and is untrusted: it is truncated to 200 bytes, control
characters are replaced by spaces, and it is HTML-escaped before use.

Responses: `204` accepted **after** the new state is durably written; `400` malformed; `401` bad or
missing token (constant-time compare); `413` body > 4 KiB; `503` state write failed. No response
body. Gatus sends the alert again at its next check until it gets a 2xx.

### 3.3 Fallback when the relay is dead

`GET /healthz` returns `200` iff the process loop is alive, the state directory is writable and the
oldest unsent Telegram effect is younger than 90 s; otherwise `503`. Gatus monitors it as a normal
endpoint named `relay` with a **direct** `telegram` alert (token held by Gatus as today). If the relay
or Caddy dies, or Telegram is unreachable through it, that direct alert is the safety net.

## 4. Configuration

### 4.1 Environment

| var | example | meaning |
|-----|---------|---------|
| `RELAY_LISTEN` | `0.0.0.0:8080` | bind address inside the container |
| `RELAY_TOKEN` | (secret) | bearer token Gatus must present |
| `RELAY_TELEGRAM_URL` | `http://caddy:8081` | base URL of the Telegram proxy, no token |
| `RELAY_CHAT_ID` | `123456789` | target chat |
| `RELAY_STATE_DIR` | `/data` | volume for `state` |
| `RELAY_CONF` | `/etc/relay/relay.conf` | dependency and tuning file |

Startup fails loudly (exit 1, one-line reason on stderr) on any missing variable, unparsable
`relay.conf`, or dependency cycle.

### 4.2 `relay.conf`

Line-oriented; `#` starts a comment; blank lines ignored; keywords are case-sensitive. No YAML/TOML:
Rattle has no parser for them and the format is small enough to prove. The names below are
**fictional**, and the file's content is the only place where real endpoints appear (section 16).

```
hold          = 20s     # delay before sending a DOWN, to let causes arrive first
flap_count    = 3       # opens within flap_window => flapping
flap_window   = 30m
flap_quiet    = 15m     # stable this long => flapping ends
edit_spacing  = 2s      # min gap between edits of the same message
resolve_ping  = true    # also send a short notifying reply when an incident fully resolves

# keys are exactly "<group>/<name>" as Gatus reports them; spaces are allowed
depends Web/*                 -> Core/ingress
depends Core/dashboard        -> Core/sso
depends Web/blog              -> Core/app-host
independent Misc/host-ping    # never has a parent (e.g. a direct ICMP check)
```

Grammar:

- `depends <child> -> <parent>`: split on the **first** ` -> `, both sides trimmed. `<child>` is an
  exact key or `Group/*`; `<parent>` is an exact key. A pattern never matches the parent itself.
- `independent <key>`: removes every parent edge of that key (overrides any `depends` rule).
- The relation is transitive. A child may have several parents. Rules are validated at startup: the
  graph over literal keys and group patterns must be acyclic (the checker is a proof target).
- A rule or key that matches no event ever seen only produces a startup `warn`, not an error.

Durations: integer + `s|m|h`.

## 5. Domain model

- **Incident**: one per endpoint key currently down. Fields: `key`, `opened_at`, `last_errors`,
  `state ∈ {Pending, Active, Resolved}`, `root: key`.
- **Root message**: one Telegram message per *root* incident. A root is an open incident with no open
  ancestor (through `depends`). Every other open incident is **impacted** by exactly one root. If several
  roots qualify (an incident with several independent open ancestors), the one opened earliest wins,
  ties broken by key order, so the choice is deterministic. The message lists the root and its impacted set.
- **Pending**: a TRIGGERED event received less than `hold` ago; nothing sent yet.

### 5.1 Transitions

| event | situation | effect |
|-------|-----------|--------|
| TRIGGERED k | k not open | create incident (Pending, `opened_at=now`); recompute roots |
| TRIGGERED k | k open | refresh `last_errors`; no new message (dedup) |
| RESOLVED k | k not open | no-op, `204` |
| RESOLVED k | k open | mark Resolved; recompute roots; schedule edit |
| tick(now) | Pending incidents older than `hold` | become Active; their root message is sent (or the existing one edited to include them) |

### 5.2 Re-rooting

When a new open incident becomes an ancestor of existing roots (late-arriving cause after a message
was already sent), those older messages are edited to a single line `↳ now tracked under <root>` and
a new root message is sent listing everything. When a root resolves while impacted incidents remain
open, the highest remaining open incidents become roots, and the old message is edited to say so.

### 5.3 Flapping

An endpoint with ≥ `flap_count` opens within `flap_window` is `Flapping`: its message is edited with a
counter (`↻ flapped 4×`) and **no further new messages** are sent for it until it has been stable for
`flap_quiet`. A stable end sends one final edit.

### 5.4 Resolution

A root message is *fully resolved* when its root and all impacted incidents are Resolved. Its header
becomes `✅ RESOLVED` with the total duration; the message is no longer touched afterwards and its
incidents are dropped from state after `24h`. Edits do not notify; if `resolve_ping = true` a short
reply that does notify is also sent.

## 6. Telegram interaction

- Calls: `sendMessage`, `editMessageText` via `RELAY_TELEGRAM_URL`, `parse_mode=HTML`,
  `disable_web_page_preview=true`.
- **Reconciliation, not event replay.** For each root message the state holds `desired_text` (derived
  deterministically from incidents) and `sent_text_hash` + `message_id`. A sender loop re-renders and
  sends/edits whenever they differ. A restart or a duplicate event therefore cannot
  leave a stale message: the next loop converges.
- `message is not modified` (HTTP 400) counts as success.
- One duplicate is possible: if Telegram accepts a message but its answer is lost, the relay sends it again.
  The Bot API has no idempotency key to prevent that.
- `401`, `403`, `404` (bad token, blocked bot) → keep the message and retry every 30 s, so `/healthz` turns red.
- Errors: `429` → wait `retry_after`; network error or `5xx` → exponential backoff 1 s → 60 s cap,
  unbounded retries; other `4xx` → log, drop that effect; a refused *new* message turns
  `/healthz` red for 10 minutes, since an alert was lost.
- Edits of one message are spaced by `edit_spacing`; sends are globally spaced by 1 s.
- Messages are capped at 4096 chars: impacted list truncated with `+N more`.

### Message shapes (English, UTC)

```
🔴 <b>DOWN</b> · Core/ingress
since 14:02:11 UTC · 3m 04s
<code>connection refused</code>

Impacted (4)
• Web/blog  • Web/shop  • Web/docs  • Media/player
```

```
✅ <b>RESOLVED</b> · Core/ingress · after 4m 12s
Impacted (4), all recovered
```

## 7. HTTP server

HTTP/1.1, `Connection: close`, one request per connection, routes `POST /v1/event` and
`GET /healthz` only (404/405 otherwise). Limits: request line + headers ≤ 8 KiB, body ≤ 4 KiB,
read timeout 5 s, at most 32 concurrent connections (excess: `503`). No TLS, no keep-alive, no
chunked requests (`411` if no `Content-Length`).

## 8. State

File `${RELAY_STATE_DIR}/state`, text, versioned, tab-separated, tabs/newlines/backslashes escaped, rewritten
whenever the state changes:

```
v1
next	<next id>
msg	<id>	incident|flap	<root key>	<telegram id>	<sent hash>	<created>	<last edit>	<closed at>	<frozen text>
inc	<key>	pending|active|resolved	<opened>	<resolved>	<msg>	<own msg>	<url>	<errors>
flap	<key>	<flapping 0|1>	<down 0|1>	<count>	<last event>	<msg>	<opens, comma separated>
ping	<id>	<msg>	<text>
```

A message that is finished is **frozen**: its final text is stored in `frozen`, its resolved incidents are
dropped, and it is garbage-collected 24 h after the last edit was delivered.

Atomic write: write `state.tmp`, `fsync`, `rename` over `state`, `fsync` the directory. On startup:
read, validate, reconcile. A corrupt file is moved to `state.corrupt-<unix>` and the relay starts
empty (logging a warning) rather than refusing to run.

## 9. Observability

Logs on stderr, one line per event: `ts level event key=value…`. No log of the token or of raw error
bodies. `/healthz` is the only status surface in v0.1.0.

## 10. Deployment (this repo's `deploy/`, generic templates)

- `compose.yaml`: services `relay` (image `ghcr.io/ethan-puyaubreau/gatus-relay-rattle:<pinned>`, read-only
  rootfs, `cap_drop: ALL`, `no-new-privileges`, volume `/data`) and `caddy` (official image).
- `Caddyfile`: listens on `:8081` on `gatus-net` only; rewrites paths to `/bot{$TELEGRAM_BOT_TOKEN}{uri}`
  and reverse-proxies to `https://api.telegram.org`.
- `.env.example` documents `TELEGRAM_BOT_TOKEN`, `RELAY_TOKEN`, `RELAY_CHAT_ID`. Real `.env` stays on
  the host, never in the repository.
- `gatus-alerting.yaml`: the snippet of 3.1.
- `relay.conf`: **not shipped**. `examples/relay.conf` is fictional; the real file is mounted from the
  host (section 16).

## 11. Build and release

1. Build locally in WSL2: bootstrap the Rattle toolchain once (4–6 h, 32 GiB), then build the relay
   **with proofs checked** (not `--unproved`). Bazel module depends on `anthropics/rattle` at a pinned
   commit.
2. Tag `v0.1.0`; GitHub Release contains the static binary, its SHA-256 and the proof-check log.
3. A GitHub Action wraps the release binary in a `FROM scratch` image and pushes it to
   `ghcr.io/ethan-puyaubreau/gatus-relay-rattle`.
4. On the host: `docker compose pull && docker compose up -d`.

The repo is public under the `ethan-puyaubreau` account, licence Apache-2.0, README and docs in English.

## 12. Proof obligations (core only)

**Status: P1 to P4 are proved of the incident register, `ledger/`. P5 and P6 are covered by tests only.**

The register's map is private, so the rest of the relay can change an incident only through its functions, whose
contracts are proved for every key type with a total order. What is **not** proved is the code in `src/core.rs`
that calls them: that it calls `open` when an alert arrives, builds the ancestor table from `relay.conf`
correctly, or renders the right text. `scripts/prove.sh` checks the proofs.

Rattle cannot prove liveness, so these are safety properties. Delivery liveness is argued by the
reconciliation loop (section 6) and covered by tests.

| id | property | what is proved |
|----|----------|----------------|
| P1 | After `step` on `TRIGGERED k`, `k` is in the open set. | `open` leaves `k` open. `activate`, `attach` and `close` never change whether it is, and `refresh` keeps its phase. Only `resolve` and `hand_over` (to a flapping message) close it. |
| P2 | `RESOLVED k` with `k` not open returns the state unchanged. | `resolve` then gives nothing back and leaves the register as it was. |
| P3 | Every open incident belongs to exactly one root message; roots have no open ancestor. | `is_root` holds exactly if no ancestor is open. `root_of` gives a root among the ancestors, or the incident itself if there is none. `attach` lists it under the given message. |
| P4 | A duplicate `TRIGGERED k` never creates a second root message. | `refresh` keeps the incident's phase, date and messages, and hands the details back only if `k` was not open. |
| P5 *(stretch)* | The dependency checker returns `Ok` only for acyclic graphs. | Tests only. |
| P6 *(stretch)* | `parse(serialize(s)) = s` for the state file. | Tests only. |

Every function also leaves all other keys' incidents alone. Eight deliberate bugs in `ledger/src/lib.rt` were tried
by hand, and each made a proof fail.

Out of scope for proofs: HTTP parsing, sockets, Telegram JSON, file I/O (memory safety only, which
Rattle gives by default). Docs state this plainly.

## 13. Tests and acceptance

Dev-only harness (Python stdlib, not shipped): a fake Telegram server recording calls, and scripted
`curl` scenarios.

| scenario | pass condition |
|----------|----------------|
| single failure, recovery | one `sendMessage`, one `editMessageText` |
| storm: parent + 5 children within `hold` | one message, children listed as impacted |
| child first, parent 30 s later | child message edited to `↳ now tracked under…`, new root message |
| duplicate TRIGGERED | no second message |
| RESOLVED without open incident | `204`, nothing sent |
| flapping ×4 | one message, counter edited, no new sends |
| kill relay mid-incident, restart | no duplicate message; message converges |
| Telegram down 5 min then up | all effects delivered once, in order |
| bad token / oversize body / malformed | `401` / `413` / `400` |
| relay stopped | Gatus' direct alert fires within one health-check cycle |

Production cut-over: run the relay with Gatus alerts duplicated to both providers for 48 h on a
single non-critical endpoint, then switch all endpoints.

## 14. Risks

- Rattle is an unmaintained research preview with known holes; this daemon is internet-adjacent only
  through Caddy, which is outbound-only. Documented in the README.
- Rattle's Bazel-monorepo assumption may make a standalone repository awkward (`tests/outside` shows
  the supported route).
- Proof generation is incomplete in the compiler; a property may need a hand-written proof or be
  demoted to a test. P5/P6 are explicitly stretch for that reason.
- Standard library gaps (no TLS, limited syscalls) are why TLS stays in Caddy.

## 15. Decisions

Settled while building: Gatus sends a custom alert again at every check until it gets a 2xx, so a `503` is
retried; the Caddyfile in `deploy/` was checked against the real Bot API with an invalid token.

Decided: repository `gatus-relay-rattle`; `hold = 20s`; `resolve_ping = true`; generic public repo;
fingerprint-based leak check; disclosed AI assistance (section 17).

## 16. Public repository vs private deployment

Nothing about the author's infrastructure may reach the public repository, in files, docs, examples,
tests, commit messages or CI logs.

| in the public repo | only on the host / private |
|--------------------|----------------------------|
| code, specs, proofs, docs | the real `relay.conf` (endpoint keys, dependency map) |
| `examples/relay.conf` with **fictional** names (`Core/ingress`, `Web/blog`) | `.env` (bot token, relay token, chat id) |
| `deploy/` compose + Caddyfile templates using placeholders | real hostnames, addresses, network layout |
| `.env.example` | the state volume |

Mechanisms:

- `.gitignore` excludes `local/`, `*.env`, `deploy/**/relay.conf`; the real files live in a private folder
  **outside** the repository and are mounted into the container read-only.
- The test harness uses only fictional keys.
- **Fingerprint leak check.** `scripts/leak-check.py` splits every tracked text file, added line and commit
  message into words, host names and addresses, hashes each with SHA-256 and fails on a match. It runs as a
  pre-push step and in CI. The committed list, `.leak-denylist.sha256`, is minimal: a digest of a guessable
  value (an IPv4 address, a common service name) can be reversed by trying them all, so those live only in
  the untracked `.git/info/leak-denylist.sha256`. This prevents accidents, nothing more.
- Documentation describes *how to model* a shared-ingress or SSO dependency generically, for instance
  "add a synthetic endpoint that only exercises your shared ingress, and make everything depend on it",
  without naming the author's.

## 17. Authorship and disclosure

- Author and committer: **Ethan Puyaubreau**. The README and `AUTHORS` state plainly that the project is
  **co-assisted by Claude (Anthropic)**: the specification was written with it, and so is the code,
  including a share of the proofs.
- README section "How this was built": which parts were generated, which parts the author decided
  (architecture, requirements, deployment), how it was checked (the proof assistant for the core,
  tests, and the fact that the author runs the tool in production), and that Rattle itself is an
  unmaintained research preview.
- Commits carry a `Co-Authored-By: Claude <noreply@anthropic.com>` trailer. No model version is written in
  any repository file or commit message.
- No attempt is made to hide or blur this; it is part of what the repository demonstrates.
