# PR #525 verification and benchmark

Baseline: `51deaea21030f3bd0ab22b844891436ccf5aef24`. Corrected version: the working tree accompanying this report. No formatter cache or dependency updates were introduced.

## Reproduction

The tracked `examples/pr525_benchmark.rs` includes the framework's actual numeric filter functions and registers them in MiniJinja. To reproduce the baseline, copy this example into an archive of the baseline commit, preserving the relative path to its filter module. Build both in release with the same toolchain. Run each executable directly after all builds/tests have finished:

```sh
cargo build --release --example pr525_benchmark
./target/release/examples/pr525_benchmark
./target/release/examples/pr525_benchmark --always
```

Only the corrected version accepts `--always`. The input is 5,000 canonical decimal strings (`0.50` through `4999.50`); each row calls `number(2)` and `currency("EUR")`, using an explicit locale. The control renders the same strings without filters. Template compilation, template lookup and context preparation precede timing. Each scenario has two warmups and seven measured renders, including output allocation. Raw rounds and control medians are in the adjacent CSV files. Net ns/filter = (filter median − control median) × 1,000,000 / 10,000; this averages the two different filters.

Environment: Rust 1.99.0 (`b940084d7`), x86-64 Linux 7.0.0-44-generic, AMD Ryzen 7 5700U (8 cores/16 threads), approximately 18.4 GiB RAM. ICU4X 2.4.0, icu_experimental 0.7.0, fixed_decimal 0.7.3 and MiniJinja 2.24.0, as pinned/resolved in the unchanged lockfile. Both builds used the default release profile and default features. No builds or test runs were active during measurement.

## Results

Times are median milliseconds per table. Delta compares corrected auto with baseline. The final column is corrected auto's net microseconds per filter call.

| Locale | Before | Auto | Always | Delta ms | Delta % | Auto µs/filter |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| ar_SA | 25.644 | 24.642 | 30.453 | -1.001 | -3.9% | 2.402 |
| bg_BG | 28.089 | 29.687 | 37.614 | +1.598 | +5.7% | 2.903 |
| cs_CZ | 28.230 | 30.713 | 38.570 | +2.483 | +8.8% | 3.000 |
| de_DE | 29.221 | 31.440 | 39.645 | +2.219 | +7.6% | 3.075 |
| el_GR | 28.635 | 28.897 | 39.324 | +0.262 | +0.9% | 2.820 |
| en_GB | 40.853 | 41.287 | 57.668 | +0.434 | +1.1% | 4.064 |
| en_US | 32.713 | 33.016 | 46.226 | +0.302 | +0.9% | 3.236 |
| fr_FR | 28.785 | 29.279 | 39.833 | +0.494 | +1.7% | 2.865 |
| hu_HU | 29.048 | 28.477 | 38.262 | -0.572 | -2.0% | 2.783 |
| it_IT | 30.322 | 28.959 | 39.474 | -1.363 | -4.5% | 2.832 |
| lv_LV | 29.641 | 28.941 | 38.639 | -0.700 | -2.4% | 2.831 |
| nl_NL | 29.266 | 28.711 | 35.575 | -0.555 | -1.9% | 2.806 |
| tr_TR | 29.277 | 28.514 | 35.807 | -0.763 | -2.6% | 2.785 |

The median across the 13 locale medians is 29.221 ms before, 28.959 ms with corrected auto, and 38.639 ms with always. These are local measurements, not the reviewer's approximately 20 ms result. Auto varies from −4.5% to +8.8% by locale in this run; a laptop's thermal/load variation and fixed execution order limit attribution of small differences. Always does additional provider/payload work and reconstructs the decimal formatter when applying the explicit policy; its extra cost is recorded rather than hidden by caching. There is no performance acceptance threshold in this correction.

The harness isolates filter rendering, not the full application view-loading stack. PHP comparison counts and byte-for-byte claims in the review were not independently reproduced here.

## Regression evidence

Before correction, the new keyboard-sign and Arabic ASCII-digit tests failed with `FormatError::Number`; the existing six selected core tests passed. The same release probe with `--verify-review` returned errors for null in all three numeric filters and for `grouping="always"` as an unknown argument. After correction, focused core tests and application view tests passed, including empty rendering of null/undefined and invalid-option rejection. The standalone probe uses MiniJinja's default value formatter (which displays a returned null as `None`); the application formatter suppresses null, and the application integration test verifies `[]`.

Full check results are recorded below after execution. Sandbox-only socket failures are distinguished from code failures.

## Executed checks

- Final SQLite integration suites: core **623 passed**, HTTP **659 passed / 1 ignored**, validation **243 passed**.
- `cargo test --workspace --all-features --lib`: **828 passed**.
- `cargo test --workspace --all-features --doc`: **1,245 passed / 7 ignored**.
- The first sandboxed core run had 621 passes and two local-socket `PermissionDenied` failures in logging tests. Re-running outside that restriction passed all 623. The first new Arabic HTTP-input fixture omitted the two fractional digits required by its existing `decimal(2)` rule; correcting the fixture made all 243 validation tests pass without weakening the rule.
- SQLite-only builds emit existing unused-import warnings for `DecimalInternals` in `crates/database/src/db/neutral/row.rs` and `ticket` in `tests/feature_database.rs`; neither import was changed in this correction.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: **passed**.
- `cargo check --no-default-features --all-targets`: **passed**. This configuration emits an existing unused-import warning for `HeadConfigInternals` in unchanged `src/head.rs`.
- `cargo fmt --all -- --check` and `git diff --check`: **passed**.

The benchmark is a repository-only example and is excluded from the facade's published package because it includes the private filter source from `/crates`. Its manifest requires `minijinja`, preserving compilation without default features.
