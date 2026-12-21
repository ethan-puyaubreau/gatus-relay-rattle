# Building the release binary with Rattle

Rattle has no prebuilt compiler: you bootstrap it from source (about 4 to 6 hours on 12 cores, 32 GiB of
memory, x86-64 Linux; WSL2 works). See the
[Rattle README](https://github.com/anthropics/rattle/blob/main/rattle/README.md#building-from-source).

```sh
git clone https://github.com/anthropics/rattle && cd rattle/rattle
(cd ../antt && rustup target add x86_64-unknown-linux-musl)
./bootstrap.sh            # produces build/rattle
```

Tip: run it in a systemd scope with a memory cap (`systemd-run --user -p MemoryMax=29G ...`) so that other
services on the machine survive an out-of-memory event.

Then, from this repository:

```sh
scripts/build-rattle.sh /path/to/rattle/rattle     # writes dist/gatus-relay-linux-x86_64 (+ .sha256)
RELAY_BIN=dist/gatus-relay-linux-x86_64 python3 tests/e2e.py   # same scenarios, on the Rattle binary
```

v0.1.0 was built from Rattle commit `3237c14` with the bootstrap's *first* compiler, which is ready after about
three hours: pass `build/stage1/bootstrap` as the script's second argument. Two separate builds gave the same
bytes, and so did the finished compiler. No proof is checked (`--unproved`).

## Checking the proofs

`ledger/` is the part with proofs. This needs [Bazelisk](https://github.com/bazelbuild/bazelisk) as `bazel`, and
copies `ledger/` into the Rattle checkout:

```sh
scripts/prove.sh /path/to/rattle/rattle        # fails unless every proof checks
scripts/prove.sh /path/to/rattle/rattle dev    # rechecks what changed, in seconds, with no verdict
```

The first run also checks Rattle's own logic and standard library, which took about 12 minutes and 12 GB of memory
on 16 threads. The result is about the source of `ledger/`: the released binary is still linked with `--unproved`.

Cargo builds the same `ledger/src/lib.rt`, after `ledger/build.rs` takes out its contracts.

Publish `dist/*` as the assets of a GitHub release; the `image` workflow wraps the binary in a `scratch` image.
