# `ripfuzz test`: Find Failed Assertions

> Status: DRAFT

`ripfuzz test` compiles a single Solidity harness file, deploys it as a test
contract on a sandbox chain, runs its optional `setup()`, and fuzzes for broken
invariants. Use it when you want to know *which invariants can break*, not just
*how bad a value can get*.

```bash
ripfuzz test path/to/Contract.sol
ripfuzz test path/to/Contract.sol:Contract
```

The fuzzer generates stateful sequences of your handler functions, checks
`invariant_*` functions after every call, and reports every distinct
`BrokenInvariantError` revert with the shortest sequence that reproduces it.
Other reverts are plain control flow (e.g. `require` guards) and never
reported.

## When to use `test` vs `max`

| Question                              | Command                  | Harness declares |
| :------------------------------------ | :----------------------- | :--------------- |
| Which invariants can fail, and where? | `ripfuzz test <harness>` | `invariant_*`    |
| What is the largest reachable value?  | `ripfuzz max <harness>`  | `value()`        |

Typical `test` use cases:

- **Protocol invariants.** Check accounting identities, conservation of assets,
  and access-control boundaries after arbitrary handler sequences.
- **Inline checks.** Report broken invariants from handler bodies, not only in
  dedicated invariant functions.
- **Regression proofing.** Keep the corpus between runs, so a campaign replays
  every previously discovered path and reports regressions fast.

If you need a number ("what is the highest value that can be reached?"), use
`ripfuzz max`. If you need the list of broken invariants, use `ripfuzz test`.

## Writing a test harness

A test harness is a normal Solidity contract with an optional constructor, an
optional `setup()`, optional `summary()`, optional `invariant_*` functions, and
one or more handler functions:

```solidity
// SPDX-License-Identifier: MIT
pragma solidity 0.8.36;

error BrokenInvariantError(string id, string description);

contract VaultHarness {
    uint256 public total;

    function setup() external {
        // Optional. Runs once after deployment, before fuzzing.
    }

    function deposit(uint256 amount) external {
        // Handler. Any external/public function that is not `setup`,
        // `summary`, or `invariant_*` is fuzzed.
        total += amount;
    }

    function invariant_total_nonzero() external view {
        // Invariant. Appended after every handler call.
        if (total >= type(uint256).max) {
            revert BrokenInvariantError({id: "TOTAL-NONZERO", description: "total must stay below uint256 max"});
        }
    }

    function summary() external {
        // Optional. Runs after the campaign on the final state.
    }
}
```

Rules:

- The contract name defaults to the file stem. Use `path/to/File.sol:Name` when
  the file contains several contracts and you want a different one.
- The constructor must take no arguments and must not be `payable`.
- `setup`, `summary`, and every `invariant_*` must take no arguments and must
  not be `payable`.
- Handler calls revert all the time (failed `require`, custom errors); that is
  expected. Only a `BrokenInvariantError` revert is a finding.

Semantics:

- **Invariants are checks, not calls.** After each committed handler call,
  every `invariant_*` function runs on a throwaway clone of the current state.
  Invariant state changes are never committed, invariants never consume
  `--max-calls`, and a revert there is reported with the sequence that produced
  the state.
- **Findings are distinct ids.** Findings are deduplicated by the
  `BrokenInvariantError` id, so the campaign reports each distinct id once, no
  matter how many paths reach it.
- **Shrinking preserves the finding.** Every finding's sequence is shrunk in
  parallel; a candidate is accepted only when a clean-state replay still
  reverts with the exact same id.

## Running it

```bash
# Bare file or fully-qualified artifact id
ripfuzz test VaultHarness.sol
ripfuzz test src/VaultHarness.sol:VaultHarness

# Common options (same as `ripfuzz max`)
ripfuzz test src/VaultHarness.sol:VaultHarness \
  --max-fuzz-runs 50000 \
  --max-calls 32 \
  --threads 8 \
  --timeout 300 \
  --max-failures 64 \
  --corpus-dir ./corpus
```

Key flags:

| Flag                | Default           | Meaning                                            |
| :------------------ | :---------------- | :------------------------------------------------- |
| `--threads`         | available cores   | Parallel fuzzer workers                            |
| `--max-fuzz-runs`   | `100000`          | Total sequences fuzzed across all threads          |
| `--max-shrink-runs` | `10000`           | Total shrink attempts across all threads           |
| `--max-calls`       | `8`               | Max handler calls per sequence                     |
| `--timeout`         | none              | Wall-clock timeout for fuzzing                     |
| `--max-failures`    | `256`             | Distinct broken invariants to collect              |
| `--corpus-dir`      | `.ripfuzz/corpus` | Where interesting sequences are persisted          |
| `--stop-on-revert`  | none              | Stop on the first revert, optionally filtered by a |
|                     |                   | `0x`-prefixed 4-byte selector (e.g. `0xaa9a98df`)  |
| `--stop-on-panic`   | none              | Stop on the first Solidity panic, optionally       |
|                     |                   | filtered by code (e.g. `0x01` for assertions)      |

## Configuration

Campaign options can also be set under `[test]` in `ripfuzz.toml`:

```toml
[test]
max_fuzz_runs = 50000
max_calls = 32
stop_on_panic = "0x01"
```

CLI flags override the matching config values, which override the built-in
defaults. See [Test Configuration](../config/test.md) for the full reference.

Stop on the first revert when unexpected reverts need debugging. Without a
value, any reverted handler or invariant call stops the campaign, except
`BrokenInvariantError` reports which are findings already. With a selector,
only reverts starting with it stop the campaign:

```bash
ripfuzz test src/VaultHarness.sol:VaultHarness --stop-on-revert
ripfuzz test src/VaultHarness.sol:VaultHarness --stop-on-revert 0xaa9a98df
```

The matching revert is recorded as a `REVERT:` finding, then shrunk and traced
like a broken invariant.

The same shape works for Solidity panics. Without a value, any panic stops the
campaign, while a code stops only that panic (`0x01` is a failed assertion,
`0x11` is arithmetic overflow):

```bash
ripfuzz test src/VaultHarness.sol:VaultHarness --stop-on-panic
ripfuzz test src/VaultHarness.sol:VaultHarness --stop-on-panic 0x01
```

The matching panic is recorded as a `PANIC:` finding carrying its code. When
both flags are set, the revert filter is checked first. like a broken
invariant.

Exit code is `0` even when broken invariants are found. Findings are results,
not campaign errors. The command fails only on harness validation errors, a
failed deployment, or a failed `setup`.

## Understanding the result

A run logs each phase:

```text
harness deployed at 0x...
setup executed for ... at 0x...
loading corpus .ripfuzz/corpus/...
replaying 17 corpus entries
corpus loaded & replayed
fuzzing started: 1 thread, 10000 runs, max 8 calls, 0 invariants, no timeout
new broken invariant GATED-BYTES32
fuzzing finished: 11 broken invariants, 10000 runs, 0s
shrinking started: 11 broken invariants, 1 thread, 10000 runs
broken invariant GATED-BYTES32 minimized from 7 calls to 1
shrinking finished: 11 broken invariants, 0s
corpus saved: 17 entries to .ripfuzz/corpus/...
broken invariant GATED-BYTES32 saved to .ripfuzz/traces/...
```

What to look at:

- **`new broken invariant`**: the `BrokenInvariantError` id, emitted once per
  distinct finding.
- **Shrunk sequences**: the minimal handler calls that still reproduce each
  broken invariant, replayed with tracing at the end of the campaign so the
  console shows the logs emitted on the way to the failure.
- **Trace files**: one per finding under `.ripfuzz/traces`, plus the optional
  `summary` run when no broken invariant was found.
- **Coverage report**: line and function hits for the whole campaign, written
  per run to `.ripfuzz/coverage` at the end of the run.
- **Run id**: the log file, traces, coverage report, and statistics of one
  campaign share their filename stem, so every file of a run is grouped by its id.
- **Fuzzing statistics**: per-handler and per-system-invariant call counts,
  wall time min/max/avg, RPC cache usage, and reverts grouped by kind with each
  kind holding its own data, written to `.ripfuzz/stats` at the end of the run.
  The report lists every broken invariant with its id, description, level
  (`function` or `system`), source function, and trace path. The list length
  matches `metadata.broken_invariants`.
- **Log file**: full campaign log under `.ripfuzz/logs`.
- **Corpus**: interesting sequences persist between campaigns, so the next run
  starts from known paths instead of rediscovering them.

## See also

- [Test Configuration](../config/test.md): the `[test]` section of
  `ripfuzz.toml`
- [Harness Contract Reference](../harness-contract.md): full harness model,
  handlers, setup, summary, cheatcodes
- [Fork Mode](../fork-mode.md): multi-fork isolation and harness storage
  sharing
- [Glossary](../glossary.md): campaign, fuzzer, shrinker, coverage terms
- [`ripfuzz max`](../max/README.md): maximize a harness value instead of
  checking invariants
