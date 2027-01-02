# Test Configuration

The `[test]` section of `ripfuzz.toml` configures `ripfuzz test` campaigns.
Every option has a default, so the section is entirely optional.

```toml
[solc]
version = "0.8.36"

[test]
threads = 8
max_fuzz_runs = 50000
max_shrink_runs = 10000
max_calls = 32
timeout = 300
max_failures = 64
stop_on_revert = "0xaa9a98df"
stop_on_panic = "0x01"
corpus_dir = ".ripfuzz/corpus"
```

## Reference

| Option            | Default               | Description                                      |
| :---------------- | :-------------------- | :----------------------------------------------- |
| `threads`         | available parallelism | Parallel fuzzer workers                          |
| `max_fuzz_runs`   | `100000`              | Total sequences fuzzed across all threads        |
| `max_shrink_runs` | `10000`               | Total shrink attempts across all threads         |
| `max_calls`       | `8`                   | Max handler calls per sequence                   |
| `timeout`         | none                  | Wall-clock timeout for fuzzing, in seconds       |
| `max_failures`    | `256`                 | Distinct broken invariants to collect            |
| `stop_on_revert`  | none                  | Stop on `any` revert or a `0x`-prefixed selector |
| `stop_on_panic`   | none                  | Stop on `any` panic or a specific panic code     |
| `corpus_dir`      | `.ripfuzz/corpus`     | Directory to load and save the corpus            |

Relative `corpus_dir` paths resolve against the project root.

### `stop_on_revert`

Accepts `"any"` (or `"*"`) to halt on any reverted call except explicit
`BrokenInvariantError` findings, or a `0x`-prefixed 4-byte error selector such
as `"0xaa9a98df"` to halt only on reverts starting with that selector.

### `stop_on_panic`

Accepts `"any"` (or `"*"`) to halt on any Solidity panic, or a panic code in
decimal or `0x`-prefixed hex such as `"0x01"` for failed assertions.

## Precedence

CLI flags override the matching `[test]` values, which override the built-in
defaults. For example, with `stop_on_panic = "0x01"` in `ripfuzz.toml`, running
`ripfuzz test Harness.sol --stop-on-panic 0x11` only stops on panic code
`0x11`.

## See also

- [`ripfuzz test`](../test/README.md): campaign workflow and flags
- [Solc Configuration](compilers/solc.md): the `[solc]` section
