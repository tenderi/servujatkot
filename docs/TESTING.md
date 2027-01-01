# Testing servujatkot

## Automated browser checks

On Linux with Python 3, Chromium or Chrome and a matching ChromeDriver on
PATH, run `cargo build --locked && python3 tests/browser.py`. The script starts
isolated loopback processes, disables player lookups and saves 1920×1080
screenshots in `target/`. Set `SHOW_ART=1` to allow external assets and
`WAIT_FOR_STALE=1` to wait for the real feed timeout and recovery.

The browser test switches to Finnish and Nordic Beer, sets manual series
data, switches the live program, restores English and Classic, clears the
graphics and checks all eight fixed previews. With `SHOW_ART=1`, inspect
`target/fi-*.png` for clipped labels and obscured draft slots.

## Without Dota

Run the [CI checks](../AGENTS.md#verification-and-releases), then start a
local server from the repository root with no GSI token or player lookups.

```sh
env -u SERVUJATKOT_TOKEN -u SERVUJATKOT_CONTROL_PASSWORD cargo run -- serve --bind 127.0.0.1:3000 --no-player-stats
```

Check the [bar](http://127.0.0.1:3000/dota/draft/demo),
[fullscreen scene](http://127.0.0.1:3000/dota/draft/full/demo) and
[still version](http://127.0.0.1:3000/dota/draft/full/demo?still=1) at
1920×1080. The demos use bundled picks, bans and player histories. Hero
art missing from cache loads over the network. Fonts and theme art are local. Change a team name on
[/control](http://127.0.0.1:3000/control) and reload a demo to see it.

For a live update, open the [bar](http://127.0.0.1:3000/dota/draft) and
[fullscreen scene](http://127.0.0.1:3000/dota/draft/full) before posting
the fixture from another terminal at the repo root.

```sh
curl -fsS -H 'Content-Type: application/json' --data-binary @data/dota/sample_draft.json \
  http://127.0.0.1:3000/gsi/dota
```

Both views should update without a reload. Clear the override on the control
page to restore the league name and tag. Repeat the POST and check that
unchanged picks do not animate again. For headless Chromium screenshots use
`--window-size=1920,1080 --virtual-time-budget=3000 --timeout=4000` to bound
the wait on pages with open SSE connections. Stop the test server before
starting a game session.

## With Dota

1. Build the release binary and follow the [install and Steam instructions](../README.md#quick-start).
   Check the account in the plan. Use `-gamestateintegration -condebug`.
2. From the repo root, start a fresh capture. Use the same token as the
   installed GSI config if you configured one.

   ```sh
   target/release/servujatkot serve --record "target/release/session-$(date +%s).jsonl"
   ```

3. Start Dota and press **F11**. Try the camera, MOUSE4, SHIFT, SPACE and
   mouse-wheel zoom. Note how the controls feel and where OBS places the bar.
4. Spectate a Captains Mode draft through hero selection. Replays work.
   Check packet counts and draft data on the control page. Compare bans,
   timers and player names against the client, especially after the last pick.
5. Press **F9**, quit Dota so it saves settings, then stop the server.
6. Run `target/release/servujatkot dota lint-log` and verify that
   `game/dota/console.log` contains `servujatkot: cast config loaded`.
   A clean report alone cannot prove the cfg ran. Pass the same `--config`
   if you installed custom TOML.
7. Run `target/release/servujatkot dota uninstall --dry-run` to check for
   differences. Confirm it read the expected userdata. See the
   [restore limits](../README.md#your-settings-and-uninstalling).

## Inspect a recording

The recorder appends a JSON object with `t_ms` and `payload` on the first
accepted packet, on game state, match ID, league, draft, roster or known
hero assignment changes, and on the next packet after 30 seconds without a
write. Changes to health alone do not trigger a write.
It strips top-level `auth`. Names and account IDs remain private session data.

To reproduce a frame, restart the token-free test server above and use
`jq` to send just the payload. Replace the filename and line number as needed.

```sh
sed -n '1p' target/release/servujatkot-session.jsonl | jq -c '.payload' |
  curl -fsS -H 'Content-Type: application/json' --data-binary @- \
    http://127.0.0.1:3000/gsi/dota
```

Keep raw sessions out of git. For a regression test, extract only the
necessary fields, sanitize identifying data and use a test token if needed.
