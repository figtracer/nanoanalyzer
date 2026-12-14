# Proofs: na-eval

Does a coding agent finish real Rust tasks better, cheaper or faster with nanoanalyzer's MCP
server than without it? Branch `swarm/na-eval`, harness in `bench/agent-eval/`.

Verdict: no clear win. With the MCP server the agent found slightly more of the items a reth
PR changes (F1 +0.026, interval 0.001 to 0.056), at 54% more tokens and 12% more time. On
bug fixes it succeeded exactly as often (17 of 20 runs in each arm), and used the server in
only 11 of 20 runs.

## Results

Agent `codex exec`, model `gpt-6-sol`, effort medium. 95% bootstrap intervals over tasks.
Time is wall time minus waits for the machine cargo lock. Tokens are input (with cached) plus
output; uncached leaves cached input out.

### Localization: 25 reth PRs, 2 runs per arm (100 runs)

| Metric | With | Without | With − without |
| --- | --- | --- | --- |
| Recall of changed items | 0.849 [0.774, 0.917] | 0.817 [0.730, 0.897] | +0.032 [−0.000, +0.066] |
| Precision | 0.876 [0.783, 0.955] | 0.861 [0.760, 0.946] | +0.015 [−0.026, +0.056] |
| F1 | 0.840 [0.764, 0.909] | 0.814 [0.729, 0.889] | +0.026 [+0.001, +0.056] |
| Tokens | 346,159 [242,893, 500,684] | 225,310 [183,036, 272,032] | +120,849 (+54%) [+42,302, +248,234] |
| Uncached tokens | 45,364 [40,155, 51,294] | 35,484 [31,028, 40,377] | +9,880 (+28%) [+7,424, +12,495] |
| Time, s | 62 [52, 74] | 55 [49, 61] | +7 (+12%) [+1, +16] |
| Tool calls | 20 [17, 24] | 15 [13, 18] | +5 [+3, +8] |
| MCP calls | 3.2 | 0 | |

Per task, the mean recall with the server was higher on 8 tasks, lower on 2 and equal on 15.

### Fixes: 9 ripgrep and 1 axum bug fixes, 2 runs per arm (40 runs)

| Metric | With | Without | With − without |
| --- | --- | --- | --- |
| Success | 0.85 [0.65, 1.00] | 0.85 [0.60, 1.00] | 0.00 [−0.15, +0.15] |
| Tokens | 945,846 [730,115, 1,195,536] | 799,517 [652,018, 949,711] | +146,329 (+18%) [−77,505, +408,419] |
| Uncached tokens | 42,287 [37,270, 47,046] | 40,010 [33,842, 46,362] | +2,278 [−1,193, +6,047] |
| Time, s | 151 [111, 210] | 130 [112, 152] | +21 [−20, +81] |
| Tool calls | 21 [19, 24] | 19 [17, 22] | +2 [−1, +5] |
| `cargo test` runs | 4.4 [3.7, 5.1] | 4.1 [3.4, 4.9] | +0.3 [−0.4, +1.0] |
| Tests run | 325 [146, 566] | 294 [147, 471] | +31 [−66, +126] |
| MCP calls | 0.7 | 0 | |

Both arms failed `3860ead1` (`--json` with `--multiline`) in all 4 runs on one of its 5 truth
tests. One run with the server broke 8 searcher tests (`4ab1862d`); one run without it missed
the truth test of `cad1f5fa`. No run timed out; no run broke a test that passed at the parent
other than that one.

### What the agents used

| Set | MCP calls | Failed | Runs with no call | Tools | Median MCP bytes per run |
| --- | --- | --- | --- | --- | --- |
| Localization | 158 | 5 | 2 of 50 | `context` 129, `outline` 21, `symbols` 6, `history` 2 | 41,595 |
| Fixes | 14 | 2 | 9 of 20 | `context` 14 | 13,909 |

`context` was the tool of choice, as the README suggests; the agents set its budget
themselves, from 1000 to 11000 tokens (3500 most often). No agent used `callers`, `callees`,
`refs`, `defs`, `tests` or `impact`. In fix runs, success was 9 of 11 runs that called the
server and 8 of 9 that did not.

Cost: 146 runs (6 pilot, 100 localization, 40 fixes), 64.5 million tokens, of which 5.7
million uncached (codex's own counts). Codex on a ChatGPT login reports no dollar cost.

## Defects

No MCP answer was wrong. The 7 failed calls (5 localization, 2 fixes) were agent mistakes,
and each error line said what was wrong:

| Call | Answer | Why |
| --- | --- | --- |
| `context HeadersStage::poll_execute`, `HeadersStage::execute` | `no item ... at HEAD` | The type is `HeaderStage`; `defs`/`context` with the right name find `<HeaderStage<P, D> as Stage<Provider>>::execute`. |
| `context crates/searcher/src/searcher/mod.rs:1`, `glue.rs:1` | `no item at ...:1` | Line 1 is a `use`; the agent wanted the file (`outline`). |
| `context crates/net/network/src/transactions/mod.rs:2653` | `no item at ...:2653` | A blank line between two items. |
| `context crates/cli/commands/src/db/migrate_v2.rs` | `no item ... at HEAD` | A file path without a line. |
| `outline crates/rpc/rpc-builder/tests/it.rs` | `no .rs file ... at HEAD` | The file does not exist (`tests/it/main.rs`). |

### Rejected

- `context <path>` or `<path>:<line>` outside an item could fall back to the file's outline or
  the nearest item. A feature wish, not a defect: the error says what happened, and the agent
  went on with `outline` or `rg`.
- `context` answers are large (median 11 KB per call on reth, 41.6 KB per run). This is the
  budget the agent asked for, and the main cost of the "with" arm, but not wrong.

No test-only or fix commits: nothing was found that a regression test could prove.

## Method

Reproduce: `python3 bench/agent-eval/score.py --check` rescores the committed runs
(`results.jsonl`) against `baseline.json`. To run again: `tasks.py loc` and `tasks.py fix`,
`harness.py verify`, `harness.py warm`, `harness.py selfcheck`, then `harness.py run`; see the
header of each script.

- Agent: `codex exec` (codex-cli 0.177.3), model `gpt-6-sol`, reasoning effort medium, in both
  arms. Claude Code headless (`claude -p`) was the planned agent, but it could not authenticate
  from the session that ran the eval (`OAuth session expired and could not be refreshed`), so
  no Claude run is in the results. `harness.py` takes the agent command in one place
  (`codex_cmd`); a Claude arm needs that function and a login.
- Same prompt, tools and settings in both arms. The only differences: the nanoanalyzer MCP
  server (`-c mcp_servers.nanoanalyzer...`), and one prompt line that says it is there.
  User config, rules, apps, plugins, web search, image tools, browser, computer use, hooks and
  multi-agent are off in both arms (`--ignore-user-config --ignore-rules --disable ...`).
  The prompt tells the agent to stay in its checkout and not to spawn agents; no run read a
  path outside its checkout (`outside_reads` is empty in every record).
- Each run: a fresh repository whose only branch is the task's base commit (objects through
  git alternates from a scratch mirror; the fix commit is not reachable from any ref), its own
  copy of a store warmed at that commit, and for fix tasks its own copy of a prebuilt target
  directory. Localization runs in the `read-only` sandbox; fix runs in `workspace-write` with
  no network, cargo offline with a private `CARGO_HOME`.
- The two arms of one task and repetition start together, one per slot, in a random slot
  order (seeded), and the next pair starts when both end. At most 2 agents run at a time.
- cargo, for the agents and the evaluator, runs through a shim under the machine cargo lock
  with 6 jobs. The shim logs the time each call waited for the lock; `time` in the tables is
  wall time minus that wait.
- Tokens are codex's own `turn.completed` usage: input (with cached input) plus output.
  `uncached` is input minus cached input plus output. Codex logged in with a ChatGPT plan
  reports no dollar cost, so there is none here.
- Intervals: 95% bootstrap over tasks (10000 resamples, seed 7); a task's value is the mean of
  its repetitions. The difference column is the mean of per-task paired differences.

### Localization (reth)

25 merged reth PRs (`tasks.py loc`, from `origin/main` at 633973f, newest first): fix, perf,
feat or refactor commits whose non-test change touches 2 to 15 existing items and adds no
more items than it changes. The agent gets the PR title and description and the linked issues,
at the parent commit, and answers with JSON (`--output-schema`): the existing items that must
change, the items it expects to add, and the tests to run.

Truth is the items the PR changed, from the syn oracle of `bench/compare/oracle/` (shares no
code with nanoanalyzer): items that exist at the parent and changed in signature or body, or
were removed or moved, outside test code (`tests/`, `benches/`, `examples/`, `testing/`,
`*tests.rs`, `test_utils`, `mod tests`, `test_*`). Items whose attributes or docs alone
changed are not truth. An answered item matches when the file is the same and the last
segment of the name is the same (the container breaks ties). Precision is matched answers over
answers; recall is matched truth over truth. Tests are recorded but not scored: computing the
tests that fail when a reth PR is reverted needs a reth build per PR.

### Fixes (ripgrep, axum)

10 merged bug fixes whose test changes are whole test files, so the test part splits off
(`tasks.py fix`, then `harness.py verify`): 9 ripgrep, 1 axum. The agent gets the linked
issue (or the PR text when there is none) at the parent. Truth tests fail with the fix's test
files on the parent and pass at the fix; the regression set is every test that passes at both
(`cargo test --workspace`). Success: after the agent ends, the fix's test files replace the
agent's copies, and every truth test and every regression-set test passes. `harness.py
selfcheck` checks the evaluator: the untouched parent fails every task with no regressions,
and the fix itself succeeds on every task (20 of 20 as expected).

## Binary

The runs started at 0c71c4d. Main moved to 3cd5545 (opt-in `--macros`, new store version)
during the localization runs. `replay.py` replayed the 38 MCP calls of the first 12 recorded
runs on both binaries: all 38 answers are byte-identical. The stores were warmed again for the
new store version and the binary swapped; each record says which binary it ran
(`na_commit`). The `macros: true` arm was not run: the run budget went to repetitions.

## Limits

- One agent and one model (codex, `gpt-6-sol`). Claude Code was not run (no login in the
  session), so the result may not carry over to it.
- Most reth PR descriptions name the functions they change, and many fix issues name the
  failing case, so grep alone finds much of the answer. Tasks where the text does not lead to
  the code would test the server harder.
- The fix set is small and mostly old: 9 of 10 are ripgrep (2022 to 2025), likely seen in
  training; 1 axum. With 10 tasks the success interval is ±15 points.
- Localization tests are recorded but not scored.
- Truth leaves out items whose attributes or docs alone changed, and items the PR added. The
  match is by file and last name segment, so `Type::new` matches the right `new` in the file
  even when the container is wrong.
- Two "without" fix runs (`3860ead1` rep 0, `4df12981` rep 0) called `~/.cargo/bin/cargo`
  directly after a shim call waited on the machine lock and was cut by the agent's command
  timeout. Their later builds skipped the lock and the 6-job limit, and the cut waits count as
  work time. `harness.py` now sets `CARGO_BUILD_JOBS=6` for the agent too.
- One "without" localization run grepped `~/.cargo/registry/src` (a dependency's source). No
  other run read outside its checkout. The sandbox did not stop reads of the mirror; nothing
  shows that a run read it.
- Times are from a shared laptop at load 1.1 to 9.0 (median 2.9). Both arms of a pair ran at
  the same time, so load hits them alike.
- `macros: true` was not run.
