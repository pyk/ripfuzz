# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a
Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `ripfuzz.toml` now supports a `[test]` section for `ripfuzz test` campaign
  options (`threads`, `max_fuzz_runs`, `max_shrink_runs`, `max_calls`,
  `timeout`, `max_failures`, `stop_on_revert`, `stop_on_panic`, and
  `corpus_dir`). CLI flags override the config values, which override the
  built-in defaults.

- `ripfuzz test` statistics now include `metadata.coverage` with the final
  bytecode-level coverage signals (contracts, edges, depths, reverts, jump
  edges, hits) and `metadata.lcov` with the source-level totals (files,
  functions, lines, and line percentage) from the generated coverage report.

- Execution traces are now saved in both `.log` and `.json` formats under
  `.ripfuzz/traces`. Both are rendered from one decoded `TraceData` tree, so
  the JSON form carries the same structured call, event, storage, and result
  data as the log. Log messages print both the `.log` and `.json` paths for
  every dumped trace.

### Changed

- Upgraded solc dependency to v0.3.7

### Fixed

- `ripfuzz test` now generates valid `bytes1` through `bytes31` handler inputs
  with zero trailing padding. Previously uniformly random fixed-bytes values
  filled all 32 bytes of the ABI word, so Solidity's ABI decoder reverted with
  empty data before the handler body ran and reported `REVERT:empty` under
  `--stop-on-revert`.

## [0.9.8] - 2026-12-28

### Added

- `ripfuzz clean` removes generated artifacts from `.ripfuzz`, keeping the solc
  binary cache under `.ripfuzz/bin` and fetched dependencies under
  `.ripfuzz/dependencies`. `--root` selects the project root.

### Changed

- `ripfuzz test` statistics rename the `invariants` array to
  `system_invariants`, so the field only lists `invariant_*` functions.

### Fixed

- Solc compilation retries spawning the compiler when the binary is briefly
  open for writing, so concurrent compilations no longer fail intermittently
  with `Text file busy`.

- `ripfuzz test` statistics now include a top-level `broken_invariants` list
  with each finding's id, description, level, source function, and trace path.
  Function-level `BrokenInvariantError` reports from handler calls are no
  longer missing from the stats report.

- Solc binaries now resolve and install under `{root}/.ripfuzz/bin`, so
  `--root` keeps compiler downloads inside the selected project root instead of
  the process working directory.

- `ripfuzz test` and `ripfuzz max` now generate valid `enum` handler inputs by
  bounding `uint8` values to the enum's variant count from the solc AST.
  Previously, arbitrary `uint8` values caused ABI decoding failures before
  handler bodies ran.

## [0.9.7] - 2026-12-21

### Added

- `ripfuzz fetch` accepts `--config`, `--root`, `--quiet`, and `--log-level`,
  matching the other commands. Relative config paths and installed dependencies
  resolve against the selected project root.

### Fixed

- Solc installation is serialized and publishes binaries atomically, so
  concurrent compilations no longer fail with `Text file busy` on a fresh
  checkout.

## [0.9.6] - 2026-09-11

### Added

- `[solc] show_warning` controls whether `ripfuzz compile`, `ripfuzz test`,
  `ripfuzz max`, and `ripfuzz exec` log solc warnings after compilation. It
  defaults to `false`, set it to `true` to show warnings.

- `ripfuzz compile <contract>` compiles a contract through the shared solc
  pipeline and logs any warnings, so diagnostics that do not fail the build are
  visible without running `test`, `max`, or `exec`. Errors still fail the
  command with the compiler output. A cached compilation skips solc entirely.

- `ripfuzz test`, `ripfuzz max`, and `ripfuzz exec` now log solc warnings after
  compilation, so diagnostics that do not fail the build stay visible in
  campaign output.

- `ripfuzz inspect storage-layout <contract>` prints the storage layout of a
  contract as a markdown table with each variable's name, type, slot, offset,
  and byte size, read directly from the `storageLayout` of the compilation
  output. The inspector reuses the shared solc pipeline, so a cached
  compilation skips solc entirely.

- `ripfuzz inspect function-source <contract> <selector>` prints the complete
  source of the function selected by its 4-byte selector together with every
  symbol it references: internal functions, modifiers, structs, enums, errors,
  events, state variables, and inherited declarations across the compilation
  unit. Each section renders with its natspec, resolving `@inheritdoc`
  directives from the inherited interface. The inspector reuses the shared solc
  pipeline, so a cached compilation skips solc entirely.

- `ripfuzz inspect external-functions <contract>` prints a report of every
  externally callable function of a contract as a markdown table with its name,
  selector, mutability, modifiers, and source location. The report classifies
  functions into mutable, view, callback, and special sections. The inspector
  reuses the shared solc pipeline, so a cached compilation skips solc entirely.

- Compiled solc outputs are now cached under a hash of the solc version and the
  standard JSON input at `{out}/{hash}.json`. Compilations with identical
  sources, settings, and compiler version reuse the cached output without
  running solc again.

- `ripfuzz fetch <name> <url>` downloads and extracts a tar.gz dependency into
  `.ripfuzz/dependencies/<name>`, hashes the archive as a sha2-256 multihash,
  and records it under `[dependencies]` in `ripfuzz.toml`. Re-running `fetch`
  for a recorded dependency updates its URL and hash instead of erroring.

- `ripfuzz test`, `ripfuzz max`, and `ripfuzz exec` now remap each dependency
  name onto its extracted sources, so
  `import {InvariantTest} from   "ripfuzz/std.sol"` compiles without manual
  remappings. See [docs/dependencies.md](docs/dependencies.md).

- `ripfuzz init` now also creates a `.gitignore` with `.ripfuzz` and `.env`
  entries. An existing `.gitignore` gets only its missing entries appended.

- `ripfuzz test`, `ripfuzz max`, and `ripfuzz exec` now deploy contracts that
  use Solidity libraries. Libraries with only internal functions are inlined by
  solc and need no deployment, while libraries with external functions are
  detected from the compilation link references, deployed first, and linked
  into the initcode, including nested library dependencies.

- `ripfuzz test` now saves a fuzzing statistics report to
  `.ripfuzz/stats/{unix-timestamp}-{id}.json` at the end of each campaign. The
  report groups campaign metadata (harness, chain id, seed, budgets, totals)
  with per-handler and per-invariant entries carrying call counts, wall time
  min/max/avg, RPC cache hits/misses/wait, and reverts grouped by decoded kind
  and message.

- `ripfuzz test` now names every per-run artifact after a single run id, so the
  log file, execution traces, coverage report, and fuzzing statistics of one
  campaign share their filename stem under `.ripfuzz`. The coverage report is
  saved per run as `.ripfuzz/coverage/{run}.info` instead of overwriting
  `lcov.info`, while the corpus keeps persisting across runs. and message.

- `ripfuzz test --stop-on-revert` stops the campaign on the first reverted
  handler or invariant call and records it as a `REVERT:` finding that is
  shrunk and traced like a broken invariant. Without a value it stops on any
  revert except `BrokenInvariantError` reports, while
  `--stop-on-revert 0xaa9a98df` stops only on reverts starting with that 4-byte
  selector.

- `ripfuzz test --stop-on-panic` stops the campaign on the first Solidity panic
  and records it as a `PANIC:` finding carrying the panic code, shrunk and
  traced like a broken invariant. Without a value it stops on any panic, while
  `--stop-on-panic 0x01` stops only on that panic code, accepting decimal or
  `0x`-prefixed hex codes. selector.

- `ripfuzz test` statistics now group reverts as a tagged `kind` enum where
  each kind holds only its own data: `Error` with selector and message, `Panic`
  with selector and code, `CustomError` with selector and the resolved error
  name, and `BrokenInvariantError` with selector and message.

### Changed

- Solc warnings are now hidden by default in `ripfuzz compile`, `ripfuzz test`,
  `ripfuzz max`, and `ripfuzz exec` output. Set `[solc] show_warning = true` in
  `ripfuzz.toml` to log them.

- Broken invariants are now reported by reverting with the
  `BrokenInvariantError` custom error instead of the `rvm.bail(Invariant)`
  cheatcode: `error BrokenInvariantError(string id, string description);`.
  Harnesses no longer need the `RVM` interface or the cheatcode address for
  invariant reporting. The error must propagate to the top of the call, a
  revert caught with `try/catch` is treated as handled and is not reported.
  Solidity `assert` panics (`Panic(0x01)`) are not findings.

- `ripfuzz test` and `ripfuzz max` now default `--threads` to the available CPU
  cores of the machine instead of a single thread.

- `--max-runs` is renamed to `--max-fuzz-runs` and now defaults to 100,000
  sequences instead of 256. A new `--max-shrink-runs` flag decouples the
  shrinker budget from the fuzzing budget and defaults to 10,000 attempts.

- Log lines that reference artifacts (corpus, coverage, trace, stats) now print
  paths relative to the project root instead of raw `Path::display()` output,
  so absolute writer paths render as e.g. `.ripfuzz/stats/run.json`.

- `ripfuzz test` and `ripfuzz max` now log `generating coverage report` before
  building the coverage report, so large codebases no longer look stalled
  between the corpus save and the coverage save.

### Fixed

- Concurrent `ripfuzz` invocations compiling the identical input no longer fail
  with `failed to write ./.ripfuzz/solc/<hash>.json`. The compilation cache now
  writes each entry through a temporary file with a unique name, so parallel
  writers never rename the same temporary file twice.

- `ripfuzz init` now installs stderr logging so command errors appear in the
  console. It writes no log file, keeping a fresh project free of `.ripfuzz`
  state.

- A `vm.prank` caller that pays value in the pranked call no longer panics the
  fuzzer. The pranked address is now loaded into the journal before the frame
  runs, so a zero-balance sponsor reverts out-of-funds cleanly instead of
  hitting an `unwrap` on an unloaded account inside revm.

## [0.9.5] - 2026-09-02

### Added

- `ripfuzz test <harness>` finds broken invariants. It compiles a harness
  through solc, deploys it on a sandbox chain, fuzzes handler sequences, checks
  `invariant_*` functions after every call on a throwaway clone, shrinks each
  reproduction, and writes traces and an `lcov.info` coverage report under
  `.ripfuzz/`. Broken invariants are `rvm.bail(Invariant)` reports,
  deduplicated by id, and argument generation is seeded from harness literals.

- `ripfuzz max <harness>` maximizes harness `value()`. Coverage-guided search
  uses per-call value deltas, shrinks the best sequence, persists a JSON
  corpus, and writes the same traces and coverage report as `ripfuzz test`.
  Optional `setup` and `summary` functions run around the campaign.

- `ripfuzz exec <script>` compiles a Solidity script, deploys it, runs `exec()`
  once, prints logs, and saves the execution trace.

- `ripfuzz init` writes a starter `ripfuzz.toml` and refuses to overwrite an
  existing file.

### Changed

- Harnesses compile through solc from `ripfuzz.toml`, not Foundry
  `forge build`. Solc settings live under `[solc]`, with `version` required.
  The legacy flat `solc = "0.8.36"` form is rejected. Compilation resolves
  remappings from the config and `{root}/remappings.txt`.

- Replaced `rvm.finding` and the `assert(false)` panic workflow with
  `rvm.bail(Invariant)`.

### Removed

- `ripfuzz run` and the Foundry-based campaign stack. Use `ripfuzz test` to
  find broken invariants and `ripfuzz max` to maximize `value()`.

- The `rvm.getCode` cheatcode.

### Fixed

- Tester campaigns keep the shortest reproducing sequence for each broken
  invariant id, so a later one-call hit replaces a longer first hit.

- Signed-integer argument generation now uses extracted negative literals, so
  gates below 256 bits are reachable.

- `ripfuzz max` generates arguments for handlers that take struct parameters,
  including arrays and nested structs.

- `ripfuzz` loads `{cwd}/.env` at startup for every command, so `vm.getEnv`
  works in `test`, `max`, and `exec`.

## [0.9.4] - 2026-08-23

### Added

- Trace decoding extracts function argument types from runtime bytecode with
  evmole when no project ABI matches the selector, so unverified and forked
  calls render decoded arguments instead of `0xselector(...)`

### Changed

- Max-mode campaigns now log under a `maxxing{threads=N}` span instead of
  `fuzz`, and their progress/finished summaries include the current best max
  `value`
- The shrink progress line now logs structured fields (`runs`, `calls`,
  `elapsed`, `call_rate`, `gas_rate`, `initial_calls`, `current_calls`),
  matching the fuzz progress summary
- Max-mode campaigns no longer print the full call sequence in the log; it
  stays available in the trace file
- Harnesses may declare an optional `summary()` function (no arguments, not
  view/pure) that ripfuzz calls once after shrinking in the traced re-run, so
  it can log a final summary that shows up at the end of the trace
- The `Found N distinct failed assertion(s)` finding now logs at `info` instead
  of `error`, since the campaign still completes successfully
- Shrunk invariant failures are now persisted to the corpus, so the next
  campaign discovers the shortest failing sequence during replay instead of
  re-fuzzing it
- Campaign logs now use `shrink{threads=N}` and `trace` spans after fuzzing, so
  the whole lifecycle reads `build` → `deploy` → `replay` → `fuzz` → `shrink` →
  `trace`; shrink progress messages also log `assertion`, `initial_calls`, and
  `final_calls` as structured fields instead of concatenated text
- The `trace` span now prints only the decoded log entries (when present) below
  the `trace:` line and the trace file path, instead of the compact trace and a
  `fulltrace:` line; the campaign log path moves to its own `log` span
- Coverage report generation now logs under a `report` span, the percentage
  line is no longer indented, and the lcov path is full like the trace and log
  paths
- Session setup logs are now grouped under `build`, `deploy{contract=...}`, and
  `replay{items=N}` spans, matching the `fuzz{threads=N}` span
- The `Loaded harness contract` and `Deployed` messages no longer repeat the
  contract name, since the `deploy` span already carries it
- The corpus replay and fuzz progress/finished summaries now collapse the
  edge/depth/revert/jump counters into a single compact `coverage` field (e.g.
  `8,407e 1,409d 17r 782j`) alongside the contract count
- Artifact parse warnings now render as `failed to parse artifact <path>` under
  the `build:load_artifacts` span, without the repeated project path

### Fixed

- Remove the redundant `contract` field from the `fuzz` log span in invariant
  and max-mode campaigns, so the line reads `fuzz{threads=N}` instead of
  `fuzz{contract=Name threads=N}`
- Invariant campaigns now report failed assertions discovered while replaying
  the corpus, instead of seeding coverage and ignoring those panics

## [0.9.3] - 2026-08-21

### Added

### Changed

- Upgraded solc dependency to v0.3.2
- ForkDB parse errors now include the raw JSON-RPC response body so provider
  failures like error objects or malformed batches are visible in fuzzer logs
- Automatic `.env` loading uses the current working directory instead of the
  project directory

### Fixed

## [0.9.2] - 2026-08-14

### Added

- `rvm.fork` resolves Flare-family network hardforks (Durango → Shanghai, Etna
  → Cancun, pre-Durango → London) from go-flare's upgrade schedule instead of
  defaulting to the newest spec
- `--max-failures N` to collect up to N distinct failed assertions (invariant
  mode only) before stopping the campaign, with each one shrunk and reported
  separately
- `max_*` harness functions: read-only, no-argument `uint256` getters where
  reverted or empty results score `0` and any value above `0` is the finding
- Trace decoding falls back to common standard events (ERC20
  `Transfer`/`Approval`, ERC721 `ApprovalForAll`, WETH9 `Deposit`/`Withdrawal`,
  Ownable `OwnershipTransferred`) when no project artifact declares them,
  rendering names and arguments instead of raw `emit Log(0x...)` lines

### Changed

- The fuzzing lifecycle is one `fuzz` tracing span carrying the harness
  contract and thread count, with consistent `started`, `progress`, and
  `finished` events; the campaign log file records the fuzz-phase duration when
  the span closes
- Per-function statistics log `kind function` as the message (e.g.
  `handler deposit calls=60.2K gas=11.14 G reverts=0`) instead of a generic
  `Function statistics` message with a `function` field
- Maxxing campaigns that find no improvement log a `warn` naming the objective
  (e.g.
  `objective=max_profit No sequence improved the max value   (best stayed at 0)`)
  instead of an `error`
- Removed the redundant `Called setup` log line and the `Ripfuzz out. see   ya`
  farewell line
- Fuzzing progress lines now log structured `key=value` fields (matching the
  final campaign summary) instead of `·`-separated prose
- Terminal log lines print a simple local `HH:MM:SS` timestamp without the
  module target; the campaign log file keeps the full RFC 3339 timestamp with
  target
- Trace output hangs children, call context, logs, storage, and result lines
  directly under each frame's name (aligned regardless of gas amount),
  replacing the `--- Call #N ---` header with a `[N]` counter on the root frame
  line
- `--fail-on-revert` is replaced by `--stop-on-revert`: any reverted
  transaction stops the campaign (invariant and maxxing mode), writes the full
  trace to `fulltrace.log`, dumps a compact trace (call context and storage
  changes omitted) to the log and stderr, names both file paths in the error,
  and exits with a failure instead of shrinking
- A failed `setup()` after a successful deployment stops the campaign like
  `--stop-on-revert`: full trace to `fulltrace.log`, compact trace to log and
  stderr, both paths named in the error
- A failed harness deployment stops the campaign like `--stop-on-revert`: full
  trace to `fulltrace.log`, compact trace to log and stderr, both paths named
  in the error
- Failed-assertion and max-value findings now dump their traces like
  `--stop-on-revert` without failing the campaign: full trace to
  `fulltrace.log` (per-finding `fulltrace-N.log` or `fulltrace-max-N.log`),
  compact trace to log and stderr, both paths named
- Maxxing campaigns no longer track failed assertions or enter the shrinker on
  a revert
- Upgraded solc dependency to v0.1.1
- Fuzzer and shrinker progress logs one compact line every 3 seconds, with the
  full statistics printed after the phase finishes
- Terminal status output now goes through `tracing`; `--disable-log` disables
  all log output (terminal and campaign log file)
- Campaign mode is selected automatically: a harness with a `max_*` function
  runs in max mode, which supports exactly one max function and rejects
  `invariant_*` functions
- Renamed the maxxing campaign type from `MaxCampaign` to `MaxxingCampaign`.
- Fuzzer types now live under `fuzzers`.
- Shrinker types now live under `shrinkers`: `Shrinker` is renamed to
  `InvariantShrinker` and `MaxShrinker` to `MaxxingShrinker`; the `max` module
  was removed.
- Campaign dispatch moved into `commands::run::run`; `CampaignKind::Max` is
  renamed to `CampaignKind::Maxxing`.

### Fixed

- Fork RPC batches that mix cached and missing keys no longer kill the fetcher
  thread with `fetcher did not receive all keys`, which stalled campaigns after
  new storage slots appeared
- Campaign worker failures are no longer swallowed: any failed or panicked
  fuzzer/shrinker thread exits the campaign after all workers settle, with the
  full cause chain (e.g.
  `revm transaction failed: database error: RPC rate limited: …`) instead of
  only the outer message
- Skipped build artifacts now warn with the artifact file path and full error
  chain instead of a bare cause message printed twice
- Build artifacts are loaded once per campaign, so trace contexts reuse them
  instead of re-reading the build output directory (which duplicated artifact
  parse errors in the log)
- `--stop-on-revert` traces stop at the first reverted transaction: only the
  calls up to and including it are re-run and dumped
- Mid-transaction `rvm.fork` switches no longer drop or leak remote state
  written earlier in the same transaction (e.g. `rvm.store`/`rvm.deal` on fork
  A then `rvm.fork` to B): journaled remote mutations commit to the active fork
  overlay before the switch, and local harness accounts stay shared across
  forks
- Fork transport JSON-RPC payloads are logged at `debug` instead of `info`, so
  default runs no longer flood the terminal with full payload lines

## [0.9.1] - 2026-08-07

### Added

- `rvm.getEnv` cheatcode to read environment variables as strings:

  ```solidity
  function getEnv(string calldata key) external returns (string memory value);
  function getEnv(string calldata key, string calldata defaultValue)
      external
      returns (string memory value);
  ```

  The single-argument form reverts when the key is missing:

  ```text
  Failed to get environment variable FOO as type string: environment variable not found
  ```

  The two-argument form returns `defaultValue` when the key is missing.

- Automatic `.env` loading from the project directory (defaults to the current
  working directory). Values are available to `rvm.getEnv`. Existing process
  environment variables take precedence over `.env`.

- `rvm.fork` cheatcode to create or select a remote chain fork:

  ```solidity
  struct ForkConfig {
      uint32 retries;
      uint64 backoffMs;
      uint64 timeoutMs;
      uint64 rateLimit;
  }

  function fork(string calldata url, uint256 blockNumber) external;
  function fork(string calldata url, uint256 blockNumber, ForkConfig config)
      external;
  ```

  Campaigns always start as an empty sandbox. Call `rvm.fork` in `setup` or
  action modifiers to opt into remote state. Multiple forks are cached and
  selected by `(url, block)`. Local accounts (harness, deployer, `rvm.addr`
  results) persist across switches. Remote state is isolated per fork, so the
  same address on two chains (e.g. a bridge on Ethereum and Polygon) keeps
  independent storage and balances. Coverage is keyed by bytecode hash, not
  address. Single-arg `rvm.fork` defaults: retries 3, backoff 100ms, timeout
  30s, no rate limit (same as the former CLI defaults).

### Changed

- RVM address is now derived from `keccak256("ripfuzz cheatcode")` instead of
  Foundry's `hevm cheat code`:

  ```text
  // before (Foundry HEVM)
  0x7109709ECfa91a80626fF3989D68f67F5b1DD12D

  // after
  0x628dC59F11F72B611132eC40437F125ba1312F08
  ```

  Harnesses must point `rvm` at the new address (ripfuzz-std `Harness` already
  does this).

- `ripfuzz run <HARNESS>` accepts a bare harness name (`Harness`) or a full
  artifact id (`src/Harness.sol:Harness`). When multiple contracts share the
  same name, the command lists the matching full ids to choose from

- Upgraded solc dependency to v0.0.14

- Campaign directory IDs include seconds
  (`.ripfuzz/campaigns/YYYY-MM-DD-HHMMSS-<uuid>/`) so campaigns started in the
  same minute are easier to tell apart

- Fork mode is driven entirely by `rvm.fork` in the harness. CLI flags
  `--rpc-url`, `--rpc-block`, `--rpc-retries`, `--rpc-backoff`,
  `--rpc-timeout`, and `--rpc-rate-limit` are removed. Single-arg
  `rvm.fork(url, block)` uses built-in defaults (retries 3, backoff 100ms,
  timeout 30s, no rate limit). Override via `rvm.fork(url, block, ForkConfig)`

- Removed the library helper `Chain::fork_with_transport`. Tests and campaigns
  create an empty sandbox and opt into remote state with `rvm.fork` only.

- Removed the startup log for spawning the test chain (including empty-sandbox
  chain id, EVM version, block number, and timestamp). Empty vs fork is decided
  at runtime by `rvm.fork`, so those defaults were misleading

### Fixed

- `rvm.fork` now applies the forked block's EVM `SpecId` (and matching mainnet
  gas params) to the active chain config. Previously only the former
  `Chain::fork` path did this, so harnesses that called `rvm.fork` kept the
  empty-sandbox hardfork instead of the remote chain's hardfork at that height
  (opcodes, gas schedule, and blob base-fee fraction).

- Traces now surface calls to empty accounts clearly. A successful call with no
  bytecode shows `← [stop] (no code)`, and a parent empty revert that follows
  such a call decodes as `no contract code at <address>` instead of plain
  `reverted`. This makes `--fail-on-revert` failures actionable when a harness
  hits remote addresses without `rvm.fork`.

## [0.9.0] - 2026-08-06

Initial public release

### Added

- `ripfuzz run <HARNESS>`: run a coverage-guided, mutational fuzzing campaign
  against a Foundry harness contract using name or `File.sol:Name` artifact ID
  syntax
- Parallel fuzzing across configurable worker threads with a shared
  coverage-guided corpus and metrics
- Invariant checking: handler invariant functions are executed after each
  generated call sequence
- Persistent corpus support: `--corpus-dir` loads and replays existing corpus
  items at campaign start and saves newly discovered coverage-increasing
  sequences
- Automatic failure shrinking with configurable `--shrink-runs`,
  `--shrink-timeout`, and `--shrink-threads`
- Fork mode against live networks via `--rpc-url` and `--rpc-block`, with
  retries, exponential backoff, rate limiting, request timeouts, and a local
  fork state cache
- `lcov.info` coverage reports per campaign, including function-level and
  source-map-derived line coverage across all resolved build artifacts
- Execution traces for deployment and setup, written to `trace.log` under
  `.ripfuzz/campaigns/<campaign-id>/`
- Foundry cheatcodes for time and chain context (`warp`, `roll`, `prevrandao`,
  `chain_id`, `coinbase`, `fee`), accounts and balances (`prank`, `deal`,
  `addr`, `nonce`, `label`), storage and bytecode (`store`, `load`, `etch`,
  `get_code`), value encoding/decoding (`parse`, `to_string`, `sign`), and
  opt-in `ffi` via `--ffi`
- `--external-project` to load additional Foundry project artifacts for
  coverage and trace resolution, including fork-mode interactions with
  separately compiled contracts
- Configurable campaign limits: `--max-runs`, `--timeout`, `--max-calls`,
  `--gas-limit`, and `--threads`
- Reproducible campaigns via `--seed`; a random seed is generated and printed
  when none is provided
- `--fail-on-revert` to treat any transaction revert as a failed assertion
- Foundry project integration: automatic builds with storage layout, handler
  deployment with configurable `--deployer` and `--deploy-value`, and library
  linking
- File logging to `fuzz.log` per campaign with configurable `--log-level` and
  `--disable-log`
- Library-first public API with `Fuzzer`, `Shrinker`, `Chain`, `Project`,
  `SharedCorpus`, `CorpusReplayer`, and `CoverageReporter` types for
  programmatic use

[unreleased]: https://github.com/pyk/ripfuzz/compare/v0.9.8...HEAD
[0.9.8]: https://github.com/pyk/ripfuzz/compare/v0.9.7...v0.9.8
[0.9.7]: https://github.com/pyk/ripfuzz/compare/v0.9.6...v0.9.7
[0.9.6]: https://github.com/pyk/ripfuzz/compare/v0.9.5...v0.9.6
[0.9.5]: https://github.com/pyk/ripfuzz/compare/v0.9.4...v0.9.5
[0.9.4]: https://github.com/pyk/ripfuzz/compare/v0.9.3...v0.9.4
[0.9.3]: https://github.com/pyk/ripfuzz/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/pyk/ripfuzz/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/pyk/ripfuzz/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/pyk/ripfuzz/releases/tag/v0.9.0
