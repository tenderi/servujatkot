# servujatkot

This is a casting PC tool for amateur Dota 2 broadcasts. Counter-Strike is
planned. Start with [README.md](README.md) for the operator workflow,
[the design](docs/DESIGN.md) for implementation choices and
[testing](docs/TESTING.md) for capture and replay.

## Where to work

- `src/main.rs` defines the CLI. Keep its flags and defaults in sync with the README.
- Edit `configs/dota/casting.toml` for observer settings. `src/dota/cfg.rs`
  generates the cfgs and checks console logs. Only set `checked` after a real
  client run with the cast marker and `dota lint-log`. The original pimpcasting
  project has no license. Do not copy its text or configs.
- `src/dota/install.rs` plans filesystem changes and `src/dota/saved.rs` reads
  Steam userdata. Preserve directory confirmation, dry runs, existing snapshot
  entries and symlink targets. `--yes` requires an explicit Dota directory.
- `src/guard.rs` checks every request before it reaches a route, starting with
  the `Host` header.
- `src/server.rs` handles axum routes, player lookups and SSE. Dota parsing,
  player assignment and maud rendering live in `src/dota/{gsi,players,overlay}.rs`.
  Preserve the fixed slot order used by `static/overlay.js` to update the DOM.
  The binary embeds local assets and fixtures. There is no Node build.
- `src/dota/broadcast.rs` holds bilingual scene text and presentation state.
  `src/server/scenes.rs` serves OBS pages and events. `src/server/console.rs`
  handles operator changes. Keep both languages, both themes, the fixed URLs
  and the switchable program source working. Update [the Finnish guide](docs/LAN-FI.md)
  when changing operator steps.
- Avoid pro-only data sources. OpenDota requests need a User-Agent. Handle
  empty histories and disabled lookups. Keep the sample draft and player
  histories consistent so tests and demos need no OpenDota requests.

## Local safeguards

- Only the user runs the game. Never write into their Dota install without
  explicit approval. Use `dota install --dry-run --dota-dir "$DOTA_DIR"`
  with the confirmed path to inspect a plan. Use temporary directories for tests.
- Treat Steam Cloud `userdata/<account>/570/local/cfg/*.vcfg` as read-only.
  Preserve the user's autoexec and binds, including F7 and `+camhold`.
  Leave the separate `~/bazecor/pimpcasting` checkout alone.
- Keep raw recordings under ignored `target/` or outside the repo. Check
  `target/release/` for local sessions. Never publish raw state or GSI tokens.

## Verification and releases

Run the same checks as CI on stable Rust before committing.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Linux CI also runs `cargo build --locked && python3 tests/browser.py`.
For overlay changes inspect all eight demo views at 1920×1080 and test live
updates. Use `SHOW_ART=1` for visual checks. After runtime or embedded asset changes, rebuild with
`cargo build --release` and remind the user to restart the server from
`target/release/servujatkot`.

Renovate automerges passing dependency PRs a week after their release
(security fixes at once). Major updates wait for the maintainer. Actions are
pinned by commit SHA, and release builds use no build cache. Merging to main
runs CI. See [Releases](README.md#releases) for artifact builds and tag
publishing.
