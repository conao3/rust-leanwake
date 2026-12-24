<p align="center">
  <img src="docs/assets/banner.png" alt="leanwake: find which Lean proofs and tactics take the most time" width="880">
</p>

<p align="center"><strong>Find the slowest proofs in a Lean 4 Lake project and the tactics that take the time</strong></p>

<p align="center">
  <a href="https://github.com/conao3/rust-leanwake/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-leanwake/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-leanwake" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a>
  <a href="lean-toolchain"><img src="https://img.shields.io/badge/Lean-v4.35.0-blue" alt="Lean v4.35.0"></a>
  <a href="https://github.com/conao3/rust-leanwake/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-leanwake?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#installation">Installation</a> |
  <a href="#find-slow-proofs">Find slow proofs</a> |
  <a href="#compare">Compare</a> |
  <a href="#ci-for-a-lean-project">CI</a> |
  <a href="#verified-rules">Verified rules</a> |
  <a href="#limitations">Limitations</a> |
  <a href="#development">Development</a> |
  <a href="results/mathlib-v4.35.0/README.md">Mathlib results</a>
</p>

# leanwake

A slow Lean build tells you which file is slow. It doesn't tell you which proof in that file takes the time, or which tactic inside the proof to change. leanwake answers both with 1 command in a Lean 4.35.0 Lake project:

```sh
nix run github:conao3/rust-leanwake -- profile list-hotspots --project-dir . --output table
```

Before, `lake build` on `tests/fixtures/hotspots` reports files:

```text
✔ [2/5] Built Hot.Quick (247ms)
✔ [3/5] Built Hot.Slow (742ms)
✔ [4/5] Built Hot (212ms)
```

After, leanwake reports the proof, the tactic and its source range:

```text
0.56 s in 6 commands and 3 files; the 6 listed take 100.0%
Seconds  Share  Location          Declaration  Heartbeats  Inside
   0.50  88.0%  Hot/Slow.lean:4   slow            3132846  decide 6:4-6:18 x1 98.7%
```

It ranks declarations by elaboration time measured without tracing, then elaborates only the listed declarations again under Lean's trace profiler to break their time down. You can save the same recordings and compare them to catch heartbeat regressions in CI. The comparison rules are defined and proved in Lean and generated into Rust with [leanfran](https://github.com/conao3/lean-leanfran).

The name pairs `Lean` with `wake`, the trail left behind by a ship (and 1 letter away from `Lake`): tracing where proof elaboration spent time and comparing 2 wakes before and after a change.

## Highlights

- `profile list-hotspots` ranks the slowest declarations and names the tactic and source range that use their time, such as `decide 6:4-6:18 x1 98.7%`.
- Ranking and times come from an untraced pass, so tracing overhead doesn't reorder the list. The second pass traces only the files that contain listed declarations.
- `profile compare-profiles` matches commands by `(Path, Key)` and exits with 253 when a command grows by more than 1,000 heartbeats and 1% (the defaults), so a CI step fails on the regression.
- 32 theorems in Lean cover matching, classification, aggregation and failure, and the CLI calls the Rust generated from them.
- Recordings carry their toolchain and measurement conditions, and leanwake rejects comparisons between recordings made under different conditions.

## Installation

Install the Rust CLI from crates.io with Cargo.

```sh
cargo install leanwake
```

The CLI also needs the native Lean helpers; `make -C native build` builds both `leanwake-adapter` and `leanwake-project` into the same directory. `LEAN_SYSROOT` is optional: when it is unset, leanwake uses the output of `lean --print-prefix`. From a matching tag checkout of this repository with Lean and Lake 4.35.0 on your `PATH`, run:

```sh
git clone --branch v0.2.1 --depth 1 https://github.com/conao3/rust-leanwake.git
cd rust-leanwake
make -C native build
export LEANWAKE_ADAPTER="$PWD/native/.lake/build/bin/leanwake-adapter"
```

With [Nix](https://nixos.org/download/) and flakes enabled:

```sh
nix run 'github:conao3/rust-leanwake?ref=v0.2.1' -- help
```

The package supplies the Rust CLI, process supervisor, native Lean adapter, pinned Lean/Lake toolchain, C compiler and Git. Compiler and Git paths are appended to PATH so caller-provided tools take precedence. To build a local checkout:

```sh
nix build
./result/bin/leanwake help
```

## Find slow proofs

Run `list-hotspots` in a Lake project. The example uses `tests/fixtures/hotspots` from this repository, where `slow` checks `(List.range 8000).length = 8000` with `decide +kernel`:

```sh
nix run github:conao3/rust-leanwake -- profile list-hotspots \
  --project-dir tests/fixtures/hotspots --jobs 4 --output table
```

```text
0.56 s in 6 commands and 3 files; the 6 listed take 100.0%
Seconds  Share  Location          Declaration  Heartbeats  Inside
   0.50  88.0%  Hot/Slow.lean:4   slow            3132846  decide 6:4-6:18 x1 98.7%
   0.03   4.8%  Hot/Slow.lean:1   small             18010  addDecl x1 85.4%
   0.03   4.8%  Hot/Quick.lean:1  double            18807  addDecl x1 84.7%
   0.01   1.5%  Hot/Slow.lean:9   termMode          85108  Meta.whnf x143 40.4%
   0.00   0.5%  Hot/Quick.lean:5  add_zero'         17296  Elab.step x2 42.1%
   0.00   0.3%  Hot/Quick.lean:3  double_zero        8411  Elab.command x1 87.6%
```

The first line gives the total elaboration time of all measured commands, the numbers of commands and files, and the share of the total taken by the listed rows. Each row is one top-level command in descending elapsed time: elapsed time in seconds, share of the total, file and start line, declaration name (the first of `Names`, or the command kind for commands that introduce no named declaration), raw heartbeats, and the largest entry of the breakdown. Declaration names omit the `_private.<module>.0.` prefix of private declarations; `Key` keeps it. `decide 6:4-6:18 x1 98.7%` means that the `decide` tactic at line 6, columns 4 to 18, ran once and took 98.7% of the declaration's traced time. Lines are one-based, columns zero-based, and end positions exclusive.

The breakdown groups the innermost tactic nodes that carry a source range by tactic kind and range, and sums their time; `x4` means the tactic node at that position ran 4 times, for example under `<;>` or `all_goals`. When a chain of nodes shares 1 range, the row names the outermost tactic that isn't a tactic sequence, `paren` or `focus`. Time outside these tactics is listed by trace class as self time (node time minus the time of its retained children), like `Meta.whnf` and `addDecl` above. A term-mode proof that spends 1% in a small tactic therefore shows the trace class that takes the rest. Breakdown shares are relative to the declaration's time in the traced pass. Entries don't overlap within one thread, but trace trees collected from parallel snapshot tasks can overlap in wall-clock time, so shares can add up to more than 100%. A sum below 100% means that the remainder is outside every retained trace node.

`--output text` prints the rows as tab-separated values without a summary or header, and `--output table` prints aligned columns with a header. Every subcommand follows this rule.

The default is `--limit 10`. JSON, the default output, carries the full data with PascalCase keys: `ElapsedNs`, `Commands`, `Files`, `FilesWithErrors`, `ListedElapsedNs`, `ListedShare` and `Hotspots`. Each hotspot has `Path`, `Module`, `Key`, `Name`, `Kind`, `Range`, `ElapsedNs`, `Share`, `Heartbeats` and `HasErrors`, and with the breakdown a `Traced` object with the traced `ElapsedNs`, `HasErrors` and every `Inside` entry (`Class`, `Kind`, `Range`, `Count`, `ElapsedNs`, `Share`). This excerpt is the hotspot of `--limit 1` on the same fixture, with the other `Inside` entries omitted:

```json
{
  "Path": "Hot/Slow.lean",
  "Module": "Hot.Slow",
  "Key": "slow",
  "Name": "slow",
  "Kind": "Lean.Parser.Command.declaration",
  "Range": {
    "Start": { "Line": 4, "Column": 0 },
    "End": { "Line": 7, "Column": 8 }
  },
  "ElapsedNs": 494825598,
  "Share": 0.8814886903975326,
  "Heartbeats": 3132846,
  "HasErrors": false,
  "Traced": {
    "ElapsedNs": 488916088,
    "HasErrors": false,
    "Inside": [
      {
        "Class": "Leanwake.tactic",
        "Kind": "Lean.Parser.Tactic.decide",
        "Range": {
          "Start": { "Line": 6, "Column": 4 },
          "End": { "Line": 6, "Column": 18 }
        },
        "Count": 1,
        "ElapsedNs": 482168967,
        "Share": 0.9861998384475333
      }
    ]
  }
}
```

`list-hotspots` measures in 2 passes. The first pass elaborates every selected file without tracing; ranking, times and shares come only from it. Tracing makes elaboration several times slower and changes the order: when the file containing lean-ritsuryo's slowest theorem was recorded alternately, the theorem took 9.3–9.4 s without tracing, 29.3–29.6 s with every trace node captured and 18.1–18.6 s with a 1 ms capture threshold. Heartbeat order differs from time order (a `decide +kernel` theorem is second by time and fifth by heartbeats). The second pass elaborates again only the files that contain listed declarations, stops after the last listed command of each file, and enables the trace profiler only for the listed commands, in time mode with a 1 ms capture threshold; tactic nodes are always kept. For one commit of lean-ritsuryo (54 files, 893 commands, `--jobs 4`), 3 pairs of runs took 40.5 s, 47.5 s and 47.6 s of wall-clock time for the first pass alone (`--detail none`) and 99.7 s, 72.8 s and 85.3 s for the whole command, an extra 53% to 146%. These are observations on a shared machine, not guarantees.

Options:

- `--project-dir DIR` measures now. `--paths PATH ...` and `--jobs N` select files and parallel workers as in `record-profile`. `--file-timeout-seconds N` applies to each file in both passes.
- `--profile file://profile.json` ranks an existing `--detail none` recording without measuring. It prints the ranking that measuring would print for that recording, without the breakdown.
- `--profile file://profile.json --project-dir DIR` resumes from an untraced checkpoint and measures only the traced breakdown. The profile must have synchronous, detail-none conditions and the same toolchain as the project; every recorded file's source hash must match. `--jobs` and `--file-timeout-seconds` control tracing; `--paths` isn't accepted because the checkpoint selects the files.
- `--detail none|steps` turns the breakdown off or on. It defaults to `steps` with `--project-dir`; `--profile` alone accepts only `none`.

Give `--project-dir`, `--profile` or both; otherwise the exit code is 252. Together they require `--detail steps` (the default). Files with errors in the untraced pass are reported on standard error, counted in `FilesWithErrors` and make the exit code 254. Errors in the traced pass also return 254 but do not discard the ranking (tracing raises heartbeats, so a proof close to `maxHeartbeats` can fail there). If the traced pass fails before producing a row's breakdown, JSON omits `Traced` for that row and text and table show `-` in its place. If a breakdown has errors, text and table add `(incomplete)` to it. Traced rows match by path and command start after checking the source hash. An errored traced command may lack the original declaration name; the listing retains the untraced key, name and ranking and marks `Traced.HasErrors=true`. Changed source and different keys on error-free traced commands are rejected.

### Mathlib checkpoints

`python3 tools/profile-mathlib.py --work-dir ~/work --output-dir ~/work/mathlib-hotspots`
uses the pinned Mathlib checkout and official elan toolchain. It saves the untraced
recording as `profile.json` before producing `hotspots.json` from checkpoint tracing.
Both phases share `stderr.log`; `metadata.json` records `RecordWallSeconds`,
`RecordExitCode`, `TraceWallSeconds` and `TraceExitCode`, as well as overall timing
and status. A recording exit of 254 still proceeds to tracing; other failures stop
before tracing, leaving its metadata fields null. The checkpoint and recording
metadata remain available even if tracing fails. With the same official toolchain
environment, retry only tracing with:

```sh
leanwake profile list-hotspots \
  --profile file://$HOME/work/mathlib-hotspots/profile.json \
  --project-dir "$HOME/work/mathlib4" --jobs 4 --limit 50 --output json
```

Generate the Markdown report with
`python3 tools/report-mathlib.py --input-dir ~/work/mathlib-hotspots --output-dir ~/work/mathlib-hotspots`.
If a local `profile.json` is present, generation derives a small `errors.json` from it.
Without that large artifact, generation and `--check` read only `errors.json`,
`hotspots.json` and `metadata.json`, including both measurement phases; `--check`
never reads the large profile. Derive a summary from an external checkpoint with
`--summarize-profile /path/to/profile.json`.
The committed [Mathlib results](results/mathlib-v4.35.0/README.md) omit the large
`profile.json`; regenerate that local artifact with the measurement command above.
Lean 4.35.0's synchronous elaboration fails on some Mathlib files that Lake builds cleanly
(also reproducible with plain `lean -DElab.async=false --setup ...`). Their commands
after the failure are missing or errored; the report lists affected files and counts.

## Record and inspect

`record-profile` writes the untraced measurement as a JSON profile that `list-hotspots --profile`, `list-commands`, `list-files` and `compare-profiles` read. The examples below use `tests/fixtures/steps`.

```sh
nix run github:conao3/rust-leanwake -- profile record-profile \
  --project-dir tests/fixtures/steps --jobs 4 --output-file base.json
nix run github:conao3/rust-leanwake -- profile list-hotspots \
  --profile file://base.json --limit 3 --output table
nix run github:conao3/rust-leanwake -- profile list-commands \
  --profile file://base.json --limit 3 --output table
```

```text
0.17 s in 12 commands and 1 file; the 3 listed take 86.9%
Seconds  Share  Location       Declaration                                Heartbeats
   0.10  59.4%  Steps.lean:3   repeated                                        34233
   0.04  22.1%  Steps.lean:22  _aux_Steps___elabRules_tacticLocalClose_1      421102
   0.01   5.4%  Steps.lean:27  simplifyMany                                    84505
```

```text
ElapsedNs  Heartbeats  Path        Key                                        HasErrors
100124209       34233  Steps.lean  repeated                                   false
 37248589      421102  Steps.lean  _aux_Steps___elabRules_tacticLocalClose_1  false
  9134710       84505  Steps.lean  simplifyMany                               false
```

`list-commands` lists commands in descending elapsed time with their heartbeats; its JSON output carries each command's full record. By default, recording selects Lake's default target modules and their transitive imports inside the project. Use `--paths File.lean Directory` to choose files and directory trees relative to the project root. Hidden paths and symbolic links are excluded, and each `--paths` argument skipped for this reason is reported on standard error. Dependencies are prepared serially, then up to `--jobs` files are measured concurrently; the default is the number of available CPUs, at most 4. Use `--jobs 1` when elapsed times matter more than recording time. When standard error is a terminal, a progress line follows each measured file.

`--file-timeout-seconds N` stops a file whose measurement exceeds N seconds, records it with `HasErrors` and continues with the other files. There is no limit by default.

```sh
nix run github:conao3/rust-leanwake -- profile list-files \
  --profile file://base.json --output table
```

```text
Path        Module  Commands  Heartbeats  ElapsedNs  HasErrors
Steps.lean  Steps         12      708133  168551042  false
```

Use `--module NAME` to match an exact Lean module name in `list-commands` or `list-files`. Both accept an inclusive `--min-ms N` (whole milliseconds) and `--min-heartbeats N` (raw heartbeats). For `list-commands`, all filters apply before `--limit`; equal elapsed times are ordered by path and key. For `list-files`, the thresholds apply to the sum of all commands in a file, excluding imports. Filters do not change the underlying profile.

`--output-file` writes a JSON profile and leaves standard output empty. Without it, the profile is written to standard output; `--output text|table` prints a file summary instead and warns that the profile is not saved. An error in 1 source is recorded with `HasErrors`; independent files continue. A process supervisor stops each subprocess group after completion or failure and when the host exits, including SIGINT, SIGTERM and SIGKILL. Processes deliberately detached into a separate process group are outside this lifecycle.

## Compare

Record the same source as `head.json`, then compare:

```sh
nix run github:conao3/rust-leanwake -- profile record-profile \
  --project-dir tests/fixtures/steps --output-file head.json
nix run github:conao3/rust-leanwake -- profile compare-profiles \
  --base-profile file://base.json --head-profile file://head.json --output table
```

```text
Regressed: 0  Improved: 0  Unchanged: 12  Added: 0  Removed: 0
Heartbeats: 708133 -> 708133; thresholds: > 1000 heartbeats and > 1%
Status  BaseHeartbeats  HeadHeartbeats  DeltaHeartbeats  Path  Key
```

Changing the fixture's `heavy` theorem from `(List.range 100).length = 100` to `(List.range 300).length = 300` and recording again produces the following comparison, with exit code 253:

```text
Regressed: 1  Improved: 0  Unchanged: 11  Added: 0  Removed: 0
Heartbeats: 708133 -> 785334; thresholds: > 1000 heartbeats and > 1%
Status     BaseHeartbeats  HeadHeartbeats  DeltaHeartbeats  Path        Key
regressed           50443          127644            77201  Steps.lean  heavy
```

Commands are matched by `(Path, Key)` and classified as `regressed`, `improved`, `unchanged`, `added` or `removed`. Comparison uses heartbeats, which are far more repeatable than elapsed time. A regression must satisfy both strict inequalities:

```text
head - base > absolute-threshold-heartbeats
(head - base) * 100 > base * relative-threshold-percent
```

Defaults are **1,000 heartbeats and 1%**. Improvement uses the same rule with base and head exchanged. Thresholds are nonnegative 64-bit integers; intermediate products and totals use arbitrary precision natural numbers. Equality at either threshold is unchanged. Added or removed commands alone don't fail CI by default.

A renamed or new command is `added`, so its cost has no base to compare with. `--added-threshold-heartbeats N` also fails the comparison when an added command takes more than N heartbeats. `Summary.AddedOverThreshold` counts those commands, and `Thresholds.AddedThresholdHeartbeats` is null without the option.

JSON output contains `Summary`, `Thresholds` and `Commands`. Unchanged rows are omitted; regressions come first, sorted by descending heartbeat increase. Missing counts are null, with zero used for their delta. The displayed range comes from head, or base for removals. Differing toolchains or conditions, unsupported schema versions, errored profiles and duplicate `(Path, Key)` identities are rejected before comparison results are emitted. Profiles recorded by different leanwake versions are compared with a warning on standard error. Detail steps comparisons use command totals, not sums of trace nodes.

Rust groups commands by `(Path, Key)` before calling the Lean rules. Since duplicate identities are rejected, the recursive matcher receives at most one command per side in each group. Aggregation uses a tail-recursive fold. The integration suite also compares one file containing 20,000 commands in reverse order on the standard process stack.

## CI for a Lean project

This pull request job records the exact base and head revisions with the same leanwake installation. Both revisions must use Lean 4.35.0. Pin the leanwake flake to a chosen revision when maintaining long-lived baselines.

```yaml
name: Elaboration costs
on:
  pull_request:
permissions:
  contents: read
jobs:
  profile:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7.0.1
        with:
          ref: ${{ github.event.pull_request.base.sha }}
          path: base
      - uses: actions/checkout@v7.0.1
        with:
          ref: ${{ github.event.pull_request.head.sha }}
          path: head
      - uses: cachix/install-nix-action@v32.1.1
      - run: nix build 'github:conao3/rust-leanwake?ref=v0.2.1' --out-link leanwake
      - run: ./leanwake/bin/leanwake profile record-profile --project-dir base --jobs 2 --output-file base.json
      - run: ./leanwake/bin/leanwake profile record-profile --project-dir head --jobs 2 --output-file head.json
      - run: ./leanwake/bin/leanwake profile list-hotspots --profile file://head.json --output table
      - run: ./leanwake/bin/leanwake profile compare-profiles --base-profile file://base.json --head-profile file://head.json --output table
```

Generate an [Actions lockfile](https://github.com/github/gh-actions-lock) for the workflow to pin its action tags to commits. The CLI returns 253 if a regression is found, causing the comparison step to fail. Recording and profile errors return 254, so a script can tell them apart.

## Inspect steps

`record-profile --detail steps` records the whole trace tree of every command:

```sh
nix run github:conao3/rust-leanwake -- profile record-profile \
  --project-dir tests/fixtures/steps --detail steps --output-file steps.json
nix run github:conao3/rust-leanwake -- profile list-steps \
  --profile file://steps.json --path Steps.lean --key repeated --limit 12 --output table
```

```text
ElapsedNs  Depth  Range     Class                   Kind
102893958      0  3:0-6:28  Elab.command            -
 96626330      1  -         Elab.def.processPreDef  -
 96481519      2  -         addDecl                 -
  3503351      1  -         Elab.definition.header  -
  3114731      2  -         Elab.step               -
  3078040      3  -         Elab.step               -
  3035969      4  -         Elab.app.args           -
  2230117      1  -         Elab.definition.value   -
  2037675      2  -         Elab.step               -
  2021880      5  -         Elab.step               -
  2009296      3  4:2-6:28  Leanwake.tactic         Lean.Parser.Tactic.tacticSeq
  2006645      6  -         Elab.step               -
```

Each command's `Steps` is a trace forest. Nodes contain `Class`, `ElapsedNs`, `Range` and `Children`; tactic nodes also contain `Kind`, the Lean syntax kind. Capture uses `trace.profiler.useHeartbeats=false`, so node times come from Lean's monotonic clock. `Leanwake.tactic` nodes preserve syntax positions by wrapping tactic elaborators, including newly registered elaborators in the measured file. 2 occurrences of the same tactic on different lines remain distinct. Macro expansion may produce several nested nodes at the same source range. Nodes without retained source syntax have a null range.

`--step-threshold-ns N` keeps nodes of at least N nanoseconds; the default is **100,000** (0.1 ms). `Leanwake.tactic` nodes are always kept. Retained children of omitted nodes are promoted to the nearest retained ancestor. Capture uses a zero threshold and filtering happens after measurement, so changing the output threshold doesn't change the measured command cost. `Depth` in `list-steps` is the depth of the retained tree, with roots at zero. Equal-cost nodes retain traversal order. Use `list-steps --min-ms N` to keep only rows taking at least N whole milliseconds. It filters the listing before `--limit` without changing depth, the recorded tree or the command's measured cost.

Trace costs include their children. Adding all nodes double-counts nested work; use the command's `Heartbeats` for comparison. Trace collection adds elaboration work, so `Detail=none` and `Detail=steps` recordings can't be compared, and `list-hotspots --profile` accepts only `Detail=none`. `list-steps` returns 254 for detail none or an unknown path/key.

## Measurement and reproducibility

The native adapter imports a file's dependencies, parses each top-level command, and measures `Command.elabCommandTopLevel` between calls to `IO.getNumHeartbeats` and `IO.monoNanosNow`. Elaboration runs synchronously with `Elab.async=false`, including source-level `set_option` overrides and nested `elabCommand` calls from custom command elaborators. An unfinished registered elaboration task marks the command and file as errored, reports a diagnostic, and stops the file. Detached tasks created outside Lean's snapshot registry are outside the measurement contract. Each source file has its own adapter process. Module linters receive the parsed command sequence, and terminal diagnostics contribute to file errors. Imported and `weak.` options are reparsed using Lean's frontend before measurement overrides are applied. Command time excludes parsing, imports, name discovery, hashing and JSON serialization; import time is recorded separately.

Heartbeats count small allocations on the elaborating thread. They are neither elapsed time nor allocated bytes. 1 unit of Lean's `maxHeartbeats` corresponds to **1,000 raw heartbeats** in a profile. Project heartbeat limits remain in effect. Recording executes elaborators and `#eval` actions as compilation does.

`Names` lists newly introduced constants with declaration ranges, ordered by range start and then name. `Key` is the first name when present. Otherwise it is:

```text
<Path>::<last component of Kind>:<first 12 hex digits of source SHA-256>#<occurrence>
```

The hash covers the command syntax's UTF-8 source, excluding surrounding trivia. Occurrences are one-based within a file for identical kind and source. Paths are relative to the project root. Lines are one-based, columns zero-based, and end positions are exclusive.

Repeated recordings of unchanged real projects on 4 cores produced:

| Project / selection | Files | Commands | Maximum command heartbeat difference | Recording time | Lake build |
| --- | ---: | ---: | ---: | ---: | ---: |
| lean-ritsuryo / default | 54 | 893 | 8 | 43.1–43.5 s | 48.4 s |
| lean-ritsuryo / all | 61 | 967 | 15 | 45.8–61.7 s | 78.1 s |
| leanassay / default | 8 | 133 | 0 | 14.1–17.7 s | 23.0 s |
| leanassay / all | 30 | 253 | 137 | 199.4–248.2 s | 147.5 s |

All files had `HasErrors=false`. Small remaining differences are preserved, rather than rounded away. The deterministic integration fixture matches exactly; this isn't a guarantee for arbitrary Lean metaprograms. Lean's lazy realization and kernel replay use additional internal mechanisms beyond the top-level async switch, and the precise source of the remaining variation isn't isolated. Another pair of leanassay / all recordings differed by at most 183. The default absolute threshold of 1,000 exceeds every observed difference, while the relative threshold also requires a change above 1%.

## Verified rules

The source is [`src/rules.rs`](src/rules.rs). Run `make sync` after editing it. Leanfran creates a local Lake workspace under `.leanfran/rust/workspace/` and checks the proofs. Commit the generated Rust in `.leanfran/rust/cache/`, `.leanfran/.gitignore` and `leanfran.manifest.json`. The CLI calls that generated implementation for matching, classification, aggregation and failure.

| Theorems | Property |
| --- | --- |
| `grows_iff` | Growth holds iff head exceeds base by more than both absolute and relative thresholds. |
| `grows_lt`, `grows_asymmetric` | Growth implies an increase and can't hold in both directions. |
| `classify_regressed`, `classify_improved` | Classification agrees with the growth predicate. |
| `equal_unchanged` | Equal counts are unchanged. |
| `swap_classification` | Swapping inputs swaps regression and improvement. |
| `regression_monotone` | Increasing head preserves regression. |
| `grows_thresholds`, `regression_thresholds`, `improvement_thresholds` | Raising thresholds can't introduce growth, regression or improvement. |
| `sameKey_iff` | Key matching holds iff both path and key agree. |
| `takeMatch_some`, `takeMatch_none`, `takeMatch_conservation` | Taking a match returns a matching entry when one exists, leaves only non-matching entries otherwise, and preserves all head entries. |
| `matching_base_once`, `matching_head_once` | Every input occurrence appears exactly once in the result. |
| `matchEntries_row_sound`, `matchFiles_row_sound` | Every emitted row is non-empty, pairs only matching keys classified by `classify`, and marks unmatched sides `removed` or `added`. |
| `matching_files_base_once`, `matching_files_head_once` | Matching across groups preserves every base and head occurrence exactly once. |
| `summary_acc_regressed`, `summary_regressed` | The fold's regression total equals the initial count plus the number of regressed rows. |
| `summary_acc_counts`, `summary_counts` | Improved, unchanged, added and removed counts equal their initial counts plus the numbers of rows with those statuses. |
| `summary_acc_heartbeats`, `summary_heartbeats` | Base and head totals equal their initial totals plus the heartbeat sums of the respective present entries. |
| `failure_iff_regression` | `failed` holds exactly when a regression exists. |
| `exceedsAdded_iff` | A row exceeds the added threshold iff it is added, a threshold is given and its heartbeats are strictly greater. |
| `addedOver_none`, `addedOver_monotone` | Without a threshold no added row counts, and raising the threshold can't increase the count. |
| `gate_iff` | The comparison fails exactly when a regression exists or an added row exceeds the threshold. |

The proofs cover the comparison definitions. These parts are trusted without a proof:

- Lean's kernel and the axioms `propext`, `Classical.choice` and `Quot.sound`.
- Leanfran's translation from Lean to Rust, its runtime, and the Rust compiler.
- The Rust host: profile parsing, rejection of duplicate identities, grouping by `(Path, Key)`, sorting and output.
- The native adapter and Lean's heartbeat counter, which produce the recorded numbers.

`make check` tests this boundary. It builds the extracted Lean with warnings as errors, runs Leankeel with [`leankeel.toml`](leankeel.toml), audits the axioms of all 32 theorems, compares the generated Rust byte for byte, checks that 6 deliberately broken implementations fail proof checking, and runs 120 differential cases between Lean and the CLI. Integration tests exercise file selection, native measurement and the host.

## Profile format

The JSON schema is version 2. This is an excerpt from an actual recording, with other commands omitted:

```json
{
  "SchemaVersion": 2,
  "Tool": {
    "Name": "leanwake",
    "Version": "0.2.1"
  },
  "Toolchain": "Lean (version 4.35.0, Release)",
  "Conditions": {
    "Async": false,
    "Detail": "none"
  },
  "Files": [
    {
      "Path": "Steps.lean",
      "Module": "Steps",
      "SourceSha256": "6adf6d5b41d62942741726bc8dd0950e618ba8b07a88689cdb225aa65262a354",
      "HasErrors": false,
      "ImportElapsedNs": 839380942,
      "Commands": [
        {
          "Key": "heavy",
          "Kind": "Lean.Parser.Command.declaration",
          "Names": [
            "heavy"
          ],
          "Range": {
            "Start": {
              "Line": 8,
              "Column": 0
            },
            "End": {
              "Line": 9,
              "Column": 16
            }
          },
          "Heartbeats": 50440,
          "ElapsedNs": 7383216,
          "HasErrors": false
        }
      ]
    }
  ]
}
```

With `Detail=steps`, every command additionally has `Steps: [...]`, whose nodes carry `ElapsedNs`; with `Detail=none`, that field is absent. Profiles with another `SchemaVersion` are rejected with exit code 254 and a message asking to record again. Unknown fields and inconsistent detail/step fields are rejected. All CLI JSON field names use PascalCase. File-valued parameters use `file://path`, and `file:///dev/stdin` reads standard input. Every command accepts `--output json|text|table`, `--debug`, `--no-debug`, `--version` and `help` at each command level. Global options can appear before or after the command names and `help`; an option value equal to `help` remains a value.

## Exit codes

| Code | Meaning |
| ---: | --- |
| 0 | Successful listing or recording, or a comparison that passes its thresholds. |
| 252 | Invalid command syntax or parameter, including malformed input JSON and `list-hotspots` without either `--project-dir` or `--profile`. |
| 253 | `compare-profiles` found a regression, or an added command over `--added-threshold-heartbeats`. |
| 254 | Project/source error, file timeout, incompatible or invalid profile, or unknown step selection. |
| 255 | Host I/O failure, missing runtime configuration, or invalid adapter protocol. |

## Limitations

- The project must declare `leanprover/lean4:v4.35.0`; `lean-toolchain` can omit the `leanprover/lean4:` or `v` prefix. Recordings from different toolchains can't be compared.
- Lake's module setup, options, plugins and `-Dname=value` arguments are supported. Other `weakLeanArgs` or `moreLeanArgs` are rejected explicitly.
- Measurements are top-level command costs. A command introducing multiple declarations has 1 cost and a list of names. leanwake doesn't split it into individual kernel declarations.
- Elapsed time depends on machine load; the shares and the order of clearly separated declarations are more stable than the absolute times. Declarations with similar times can change places between runs.
- The breakdown covers retained trace nodes. Work outside them appears only as the part of the share that the listed entries don't cover.
- Trace locations depend on retained syntax. Generated tactic syntax can share its macro call's range, and many internal trace classes have no position.
- Very detailed recordings can require substantial memory and disk space. The output threshold reduces retained JSON, but all trace capture still runs.
- Synchronous elaboration (`Elab.async=false`) in Lean 4.35.0 fails on 40 of the 8,625 files in Mathlib v4.35.0 that Lake builds cleanly in asynchronous mode (reproducible with `lean -DElab.async=false --setup ...`); commands after each failure in those files are missing or marked errored, as recorded in [`results/mathlib-v4.35.0/README.md`](results/mathlib-v4.35.0/README.md).
- Time-based regression gates, graphs and cross-toolchain comparison are outside this release's validated scope.
- The full check runs on Linux. For Apple Silicon, CI only runs `nix build`, which includes the integration tests that aren't specific to Linux.

## Related tools

- [Lean `trace.profiler`](https://github.com/leanprover/lean4/blob/v4.35.0/src/Lean/Util/Trace.lean#L175-L235): built-in nested tracing with time or heartbeat measurements. leanwake uses it for the breakdown.
- [lean-source-profiler](https://github.com/Vilin97/lean-source-profiler): source-level timing of files, declarations, tactics and terms, with VS Code overlays and a repository viewer.
- [leanprof](https://github.com/unbalancedparentheses/leanprof): runtime and elaboration profiling with file, declaration, term and tactic time and heartbeats, source attribution, and CI comparisons of declaration heartbeats.
- [lakeprof](https://github.com/Kha/lakeprof): Lake build job timing and critical-path analysis.
- [Radar](https://github.com/leanprover/radar): performance measurements across Lean revisions.

lean-source-profiler and leanprof also measure declaration and tactic time. leanwake takes its ranking and times from an untraced measurement and traces only the declarations it lists. Its comparison rules are proved in Lean, and its recordings carry their measurement conditions (toolchain, synchronous elaboration, detail), so comparing recordings made under different conditions fails instead of producing results.

## Development

`nix develop --command make audit` runs leanassay at
`da091b2d76c449ecb2894de1e7f9650c5a2edb0f` on the generated comparison functions.
The audit checks 114 mutants across 13 functions (96 killed, 5 equivalent, 13 stillborn),
with zero holes and zero timeouts. The strict Lake build fails on holes and warnings. Run it after
changing those functions or their theorems; CI runs it when they change.

```sh
nix develop --command make check
nix build
git config core.hooksPath .githooks
```

`make check` builds both components, verifies version alignment and Mathlib report scripts, checks formatting and Clippy, checks the Lean proofs and generated Rust, runs unit and executable integration tests, and builds and tests the installed package. `nix fmt` formats Git-tracked files; stage new source files before checking them. `nix build` builds the packaged CLI and adapters with `LEANFRAN_OFFLINE=1` and runs integration tests inside the Nix sandbox. Installation tests invoke the actual wrapper with an empty PATH to compile a plugin and fetch a local Git dependency, then check that caller-provided compiler and Git commands take precedence. The pre-commit hook and GitHub Actions use `make check`. See [`AGENTS.md`](AGENTS.md) for component responsibilities and regeneration commands.

## Release

Maintainers can publish a patch release from `master` with the following command.
Use `minor` or `major` for a larger version bump.

```sh
gh workflow run release.yml --repo conao3/rust-leanwake --ref master -f version_bump=patch
```

## License

[Apache-2.0](LICENSE).
