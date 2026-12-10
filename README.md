# Peng (鹏)

> 北冥有鱼，其名为鲲……化而为鸟，其名为鹏。

A coding-agent harness built for one thing: **cost per pass on FrontierHarness Arena.**

The arena scores four numbers — pass rate, cost per pass, cache hit rate, time per pass.
Three of them are token bookkeeping. So this harness is written to spend as few
tokens as possible and to keep the provider's prompt cache hot, and it refuses to
grow features that do neither.

It is the speed-oriented successor to [kunkun](../kun). Kunkun's 20 tools, evaluation
subsystem, memory pipeline and dashboard are not here on purpose: on this benchmark
they cost tokens and buy no passes.

## What it actually optimises

| Lever | Kunkun v0.9 (measured) | Peng | Why it matters |
|---|---|---|---|
| Tool schemas | 10,664 bytes / 20 tools | **2,809 bytes / 6 tools** | Schemas ride on *every* request |
| Turn-0 input | 6,472 tokens | **~818 tokens (estimated)** | 24% of a session's input is this fixed block |
| bash output cap | 100,000 chars | **50 KB, head+tail, spilled to disk** | One bad build log used to inject ~40k tokens into all later turns |
| System prompt | 330 chars | 464 chars | Kept tiny; nothing volatile in it |
| Prefix stability | date with time | **no volatile content at all** | Cache hits are billed at ~1/10 |

The rules that follow from that:

1. **Byte-stable prefix.** No timestamps, no turn counters, no session ids, no dynamic
   tool lists. History is append-only, so the cached prefix only grows.
2. **Truncate at the source, not after the fact.** Compaction rewrites the prefix and
   throws away the cache. Clipping the tool result never costs anything.
3. **Six tools.** A seventh has to earn its bytes.

## Build and run

```bash
cargo build --release        # target/release/peng  (~3.3 MB)
```

```bash
export PENG_API_KEY=sk-...
peng "fix the failing test in src/parser.rs"
peng -C /path/to/repo --task-file task.txt
peng --inspect               # print the fixed per-request overhead and exit
peng --json "..."            # machine-readable run summary
```

It also honours Harbor's command-agent contract: with no task argument it reads
`INSTRUCTION_FILE`, which is what `adapters/command_agent.py` sets up inside the
task container. That means the submission path is a two-line `install`/`run` script
and a static binary — no Python, no pip, no dependency drift across 100 trials.

### Environment

| Variable | Meaning | Default |
|---|---|---|
| `PENG_API_KEY` | API key (falls back to `DEEPSEEK_API_KEY`, `OPENAI_API_KEY`) | required |
| `PENG_BASE_URL` | OpenAI-compatible base URL | `https://api.deepseek.com` |
| `PENG_MODEL` | Model id | `deepseek-v4.1-flash` |
| `PENG_MAX_TURNS` | Turn ceiling | `60` |
| `PENG_TOOL_MAX_BYTES` | Tool output cap before spilling | `51200` |
| `PENG_TOOL_MAX_LINES` | Tool output line cap | `2000` |
| `PENG_CONTEXT_BUDGET` | Rough token budget before compaction | `96000` |
| `PENG_PRICE_INPUT` / `_CACHED` / `_OUTPUT` | USD per million tokens, for the printed estimate | `0.28 / 0.028 / 0.42` |

Cost figures are estimates for comparison only; the arena recomputes from list
prices and reported tokens.

## Tool surface

| Tool | Purpose |
|---|---|
| `bash` | shell command, output to scratch file so a flooding child cannot deadlock the pipe |
| `read` | numbered lines, windowed via `offset`/`limit` |
| `write` | create or overwrite, makes parent dirs |
| `edit` | exact replace, fails loudly on ambiguous matches |
| `glob` | gitignore-aware file walk |
| `grep` | gitignore-aware regex search |

`glob` and `grep` walk in-process with the `ignore` crate rather than shelling out to
`fd`/`rg`. That keeps the binary self-contained — the container gets one file, not a
toolchain.

## Test offline

No key, no spend:

```bash
python scripts/mock_llm.py --port 8899     # scripted 3-turn SSE conversation
PENG_API_KEY=x PENG_BASE_URL=http://127.0.0.1:8899 PENG_MODEL=mock \
  ./target/debug/peng.exe -C /tmp/ws --json "write 42 to answer.txt then cat it"
```

```bash
cargo test --offline                        # 16 tests
```

The unit tests lock in the properties that matter: schema size budget, spec
determinism, prompt size and absence of volatile content, head+tail truncation with
spill, edit ambiguity rejection, and glob/grep filtering.

## Status

Working: agent loop, streaming SSE with reasoning capture, six tools, truncation
with spill, compaction, usage/cache/cost accounting, `--inspect`, `--json`,
Harbor `INSTRUCTION_FILE` contract.

Not built yet: the arena submission itself (needs a Runta runtime or a Harbor job),
and any tuning against real pass rates — there is no benchmark access from this
machine, so every number above except kunkun's is a projection.

## Building in this environment

Cargo's HTTP client here hangs behind a dead local proxy (`127.0.0.1:7890`), while
`curl` reaches `static.crates.io` fine. `scripts/preload_crates.py` walks
`Cargo.lock`, downloads any missing `.crate` files with curl, and drops them into
the cargo cache so `cargo build --offline` works.
