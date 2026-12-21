# gatus-relay

Turns [Gatus](https://github.com/TwiN/gatus) alerts into **one Telegram message per incident**, written in
[Rattle](https://github.com/anthropics/rattle), an experimental language. The repository is called
`gatus-relay-rattle` so that a sibling implementation in another language can live in its own repository.

> **Status: v0.1.0, runs in production for its author. Rattle itself is a research preview that Anthropic
> describes as unmaintained, not security audited and not for production.** Read [Limits](#limits).

## What it does

Gatus alerts each endpoint on its own, so one failure upstream becomes a dozen notifications. gatus-relay sits
between Gatus and Telegram and:

- **groups by cause**: you declare which endpoints depend on which, and twelve alerts become one message,
  "root cause: `Core/ingress`, 11 impacted";
- **waits a moment** (`hold`, 20 s by default) so that a cause can arrive before its victims, and stays silent
  about a blip that recovers inside that window;
- **edits the message in place** when things recover, then sends a short notifying reply;
- **mutes flapping** endpoints into a single, edited message;
- **survives restarts and Telegram outages**: its state is a small file written atomically, and what the chat
  shows is always reconciled with what the state says it should show.

```
Gatus ──POST /v1/event──▶ gatus-relay ──plain HTTP──▶ Caddy ──HTTPS──▶ api.telegram.org
                          (Rattle, static binary)     (adds the bot token; relay never sees it)
```

Rattle's standard library has no TLS, so a Caddy container terminates it and holds the bot token.

## Quick start

1. In your Gatus config add the alert provider and join the `gatus-net` Docker network:
   [`deploy/gatus-alerting.yaml`](deploy/gatus-alerting.yaml).
2. Copy [`examples/relay.conf`](examples/relay.conf) to `deploy/relay.conf` and describe **your** endpoints and
   dependencies. Keys are `<group>/<name>` exactly as Gatus reports them.
3. Copy `deploy/.env.example` to `deploy/.env` and fill in the secrets.
4. `docker compose -f deploy/compose.yaml up -d`.
5. Check the file without starting anything: `gatus-relay --check-conf relay.conf`.

The relay answers `GET /healthz` (200 while it can write its state and Telegram keeps up). Keep a **direct**
Telegram alert on that endpoint in Gatus, as shown in the example, so you still hear about it if the relay,
Caddy or Telegram's path dies.

Secrets, your real `relay.conf` and your hostnames stay on the host. This repository carries none of them, and
a fingerprint-based [leak check](scripts/leak-check.py) keeps it that way.

## Configuration

Environment: `RELAY_TOKEN`, `RELAY_CHAT_ID`, `RELAY_TELEGRAM_URL` (required), `RELAY_LISTEN`
(`0.0.0.0:8080`), `RELAY_STATE_DIR` (`/data`), `RELAY_CONF` (`/etc/relay/relay.conf`).
`relay.conf` is documented in [`examples/relay.conf`](examples/relay.conf) and in [SPEC.md](SPEC.md).

## Limits

- **Rattle is experimental.** Anthropic's README says it is not security audited, has known holes and is not
  maintained. This daemon only accepts traffic from your Gatus on an internal Docker network and only talks out
  through Caddy; keep it that way. Do not expose port 8080.
- x86-64 Linux only. Single-threaded by design: a slow Telegram call delays webhooks by a few seconds at worst.
- Times are UTC. Telegram messages are in English. One chat, one provider.
- No acknowledge buttons, no escalation, no digest. See the non-goals in [SPEC.md](SPEC.md).

## How this was built

**This project is co-assisted by Claude (Anthropic), and says so.**

- The author, Ethan Puyaubreau, decided what to build and how it runs: the problem, the architecture (a relay in
  front of Telegram with Caddy holding the token), the rules for grouping and flapping, the deployment, the safety
  net and the rule that the public repository stays generic. He runs it on his own monitoring.
- Claude wrote the specification with him, then the code, the tests and these documents, working autonomously
  on a written specification that the author had validated.
- How it is checked: unit tests and end-to-end scenarios against a fake Telegram (`tests/`), run in CI with a stock
  Rust toolchain; the same scenarios against the binary built with Rattle; and the fact that it runs for real.
- **Only the incident register is proved, and the released binary has no verdict.** [`ledger/`](ledger) is a
  Rattle crate with contracts, and its proofs check: opening an incident opens it, a repeated alert never changes
  its message, a recovery with nothing open changes nothing, no function touches another endpoint's incident, and
  each incident gets one root. The code that calls it, and the HTTP, Telegram, configuration and state file code,
  are covered by tests only. The binary is linked with `--unproved`, for which Rattle makes no guarantee.
  [SPEC.md](SPEC.md#12-proof-obligations-core-only) lists each claim. Run `scripts/prove.sh` to check them.

## Building

Development uses Cargo with a stock toolchain: `cargo test`, then
`RELAY_BIN=target/debug/gatus-relay python3 tests/e2e.py`. The released binary is built with Rattle:
see [`docs/BUILDING.md`](docs/BUILDING.md).

## Licence

Apache-2.0, like Rattle. See [LICENSE](LICENSE) and [AUTHORS](AUTHORS).
