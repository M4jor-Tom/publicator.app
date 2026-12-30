# docs/

Read the owning feature before changing code. Each Gherkin spec describes behavior. [The feature index](features/index.toml) lists its code, tests, and run/verify commands under the `.feature` filename without its extension. Use `verify` for offline validation; `run` can operate on real data or services.

## Features

- [Configuration](features/config.feature) — data-directory configuration and validation.
- [Publications store](features/publications-store.feature) — JSON data contract, locks, atomic writes and recovery state.
- [Images and thumbnails](features/images-thumbnails.feature) — candidate discovery, cache and upload preparation.
- [Gallery UI](features/gallery-ui.feature) — native Iced Pick / Calendar workflow.
- [AI metadata](features/ai-metadata.feature) — OpenRouter and local Ollama generation and consent.
- [Scheduling](features/scheduling.feature) — timezone-aware dates and capacity.
- [Calendar](features/calendar.feature) — board of publication cards with state badges, upcoming slots with their free places, an Unscheduled strip and a side panel that describes, generates, schedules, locks and deletes an unsent publication, a panel for platform selection, DeviantArt options and recovery, and a toolbar with generation controls, bulk selection and Publish ready (N); dragging a card onto a place, free slot or day moves it, and the cards a move changed are outlined.
- [Prompt mapping](features/prompt-mapping.feature) — content-addressed Git archive mapping.
- [DeviantArt publishing](features/deviantart-publish.feature) — Rust orchestration and retained Python Playwright boundary.
- [Factory model routing](features/factory-model-routing.feature) — shared tiers and Pi model selection.
- [Factory queue](features/factory-queue.feature) — issues blocked by an open issue wait without a slot.

## Architecture decisions

- [0009 Separate interfaces, application operations and Store](adr/0009-separate-interfaces-application-operations-and-store.md) — historical Python/HTTP decision, superseded for the application interface by:
- [0010 Rust core and native Iced interface](adr/0010-rust-core-and-native-iced-interface.md).

Feature-specific behavior belongs with its owner. Preserve historical ADR context; do not treat it as current runtime guidance. [ROADMAP](ROADMAP.md) lists open work only.

## Rust quality checks

Run `nix develop -c quality` from this checkout. The same command runs on every GitHub
push and pull request. No Sonar account, server, container, or analysis history is
needed. Nix pins Rustfmt, Clippy and rust-code-analysis through `flake.lock`, and
jscpd through a versioned, hash-verified upstream static binary in `flake.nix`.

The command runs every pytest test under `tests/python` (gate regression, worker
and browser tests; no live browser or service), formatting, Clippy with warnings as
errors, the Rust test suite with the `desktop` feature, the headless
(`--no-default-features`) suite in its own `CARGO_TARGET_DIR` subdirectory `headless`,
and complexity/duplication analysis. It runs every check even if an earlier check fails.
Rust files under `src/`, `tests/`, and `examples/` are scanned, including inline tests;
build output and external publication data are outside these roots.

GitHub Actions runs four jobs on pushes, pull requests and manual runs:

- `quality`: `nix develop -c quality` (including agent hook tests), plus
  `nix develop -c cargo test --locked --all-features` for the packaged GPU feature set and doctests.
- `native-acceptance`: `nix develop -c native-acceptance` (see [testing](testing.md)).
- `packages`: `nix flake check -L`, the same check as the local pre-commit hook.
- `mutate`: `nix develop -c mutate` tests changed Rust with the `desktop` feature
  (`.cargo/mutants.toml`). Branch and local runs compare against the merge base with `master`,
  pull requests against their base, pushes to `master` against the previous tip, and manual
  runs on `master` against the parent. The gate fails below 80 % killed and prints each survivor as
  `survivor file:line`. `mutate full` mutates everything.

`nix flake check -L` builds the CLI and desktop packages and runs
`checks.x86_64-linux.package-smoke`. From an unrelated temporary directory with an empty
environment, that check runs the wrapped `publicator validate` and `publicator-ui --help`,
has the CLI wrapper's injected worker check its steps against the injected skill, and has the
desktop wrapper's own `xdg-open` hand a URL to a fake `$BROWSER`.

- Cognitive complexity: maximum **15 per function/closure**.
- Cyclomatic complexity: maximum **10 per function/closure**.
- Duplication: **no repeated blocks of at least 100 tokens and 10 lines**;
  comments and whitespace are ignored, identifiers/literals are not normalized.
- Existing violations fail too. There are no baseline exemptions or blanket
  suppressions. These tools do not implement every Sonar rule or prove absence
  of defects. Rustfmt/Clippy/tests cover compilation and behavior; the metrics
  analyzer works on syntax, not macro-expanded code.

Activate the checked-in hook once per clone (first check whether you already use
another hooks directory):

```sh
git config --get core.hooksPath
git config --local core.hooksPath .githooks
```

`pre-commit` runs `nix flake check -L` on the checkout, except on `factory/*` branches
where `factory/checks.sh` runs it. The agents' end-of-turn hook runs `quality lint`
(formatting and Clippy). There is no local push hook.

CI does not depend on local hook setup. Push a branch first, wait for the checks on
that commit, then merge or fast-forward `master` without bypassing its rules.

To inspect only duplication and complexity: `nix develop -c bash scripts/check-metrics.sh`.
To test the gates: `nix develop -c python -m unittest discover -s tests/python -p test_quality.py -v`.
Failures print findings in the terminal/Actions log; temporary analyzer JSON is
removed on exit. Fix existing findings rather than raising thresholds to make
an initial run pass.

[Behaviour-to-gate map](testing.md) names the check (automated or supervised) behind each
publishing safety transition and the paths no check measures.

## Maintaining

- Document each symbol in the feature that owns its implementation; other files link there.
- `src/` and `assets/publicationsSchema.json` are Rust application/code assets. `python/publicator_da/` is browser-only. The publishing skill remains a static manual/recovery contract.
- Update feature docs, tests and code together. `tests/docs.rs` checks concrete paths in maintained Markdown, validates the feature index, and parses every Gherkin spec. Scenarios document behavior; the indexed tests exercise it. Markdown glob/placeholders, ROADMAP and historical ADR paths are intentionally excluded.
- Add architecture decisions with the next ADR number; mark superseded decisions without erasing history.
- Plans, execution reports, screenshots and temporary fixtures belong in `/tmp`, not Git.
