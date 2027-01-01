# servujatkot

Servujatkot combines a Dota 2 observer config and two OBS draft overlays in
one binary. **F11** loads the casting setup and **F9** loads the play config.
Dota's Game State Integration (GSI) feeds a transparent picks and bans bar
and a fullscreen scene with animated heroes.

Linux and Windows builds discover Steam libraries and check whether Dota
is running. The Windows workflow runs tests, but a live Windows cast still
needs verification. In PowerShell, use `.\servujatkot.exe` for a local
binary named `servujatkot.exe`.

See [testing](docs/TESTING.md) to try the overlays without a game and
[design](docs/DESIGN.md) for internals and planned Counter-Strike support.

## Quick start

### 1. Build on Linux

Use stable Rust (the manifest specifies Rust 1.90 or newer). From a shell
with access to the repository, run

```sh
git clone https://github.com/tenderi/servujatkot.git
cd servujatkot
cargo build --release
export PATH="$PWD/target/release:$PATH"
```

This puts the binary on the current shell's path. You can also use a
[release binary](#releases).

### 2. Install into Dota

Quit Dota first, then:

```sh
servujatkot dota install --dry-run   # optional: list what it would write
servujatkot dota install
```

Confirm the discovered folder, then review the plan before approving writes.
Check the Steam account under `userdata`, especially on shared PCs. The
first install uses the newest `user_convars_0_slot0.vcfg`. Reinstalls and
uninstall use the original snapshot account. Set `SERVUJATKOT_STEAM_DIR`
to restrict discovery to one Steam root containing `userdata`. An explicit
`--dota-dir` selects only the game folder.

If the account is wrong, cancel before writing. Without userdata, installation
requires `--allow-missing-userdata`, even with `--yes`. This loses the ability
to restore your original binds. Dry runs still work without this flag.

### 3. Set Steam launch options

In Steam, right-click Dota 2, choose **Properties**, and set **Launch Options** to:

```
-gamestateintegration -condebug
```

- `-gamestateintegration` is required for the overlay; without it Dota sends nothing.
- `-condebug` writes `console.log`, which `dota lint-log` reads (step 6).
- If F11 does nothing in game, add `+exec autoexec` too.

### 4. Cast

Start Dota. **F11** loads the casting setup and **F9** loads your [play config](#your-settings-and-uninstalling).
MOUSE4 toggles assisted camera. SHIFT toggles it on press and release.
Hold SPACE to follow the selected hero with assisted camera off.

### 5. Run the draft overlay

```sh
servujatkot serve
```

Leave it running while you cast.

1. Open http://127.0.0.1:3000/control in a browser. League matches fill in
   team names, tags and the series score automatically. Type names there to
   override them.
2. In OBS, add a **Browser** source, 1920×1080, with one of these URLs:
   - `http://127.0.0.1:3000/dota/draft`: a bar along the bottom. The page is
     transparent, so put it above the game capture.
   - `http://127.0.0.1:3000/dota/draft/full`: a fullscreen draft scene with
     animated hero art. Add `?still=1` for still images if OBS stutters.
3. Spectate a Captains Mode game in Dota: a live game in Watch, or a lobby slot
   as broadcaster, or a replay. The control page should show packets arriving and
   `Draft data: yes`, and the bar appears during the draft.

**Control during a cast.** Feed and player status refresh every five seconds
without discarding edits. Open **Correct picks, bans and players** to override
live slots. Choose heroes by name or enter their class. A blank field follows
Dota, and `-` hides the slot or player. Save team names and corrections
separately. **Reset match** clears the current feed, counters and overrides
between games. New packets repopulate the display.

After 30 seconds without an accepted packet, the bar disappears and the
fullscreen scene goes idle. Both resume on the next update.

**Who plays each pick.** When a hero is picked, the overlays name the player
most likely to play it, guessed from each player's public games (all time) on
[OpenDota](https://www.opendota.com) (no account needed). When GSI reports a
player’s hero ID, that assignment takes precedence. The control
page lists each player's lookup status. Players with no public data can turn on
**Expose Public Match Data** in Dota's settings; it counts for games played
after that. Use `serve --player-days 365` to count only the last year, or
`--no-player-stats` to turn lookups off.

To line up the layout without a game, add `/demo` to either path
(`/dota/draft/demo`, `/dota/draft/full/demo`); it shows a real mid-draft moment.
The demos bundle player stats and read team names on reload. Manual slot
corrections apply only to live views.

**Optional offline art.** Run the following on the server while online.

```sh
servujatkot dota cache-heroes          # portraits and still renders
servujatkot dota cache-heroes --video  # also fetch animations (hundreds of MB)
```

Use `--hero earthshaker` to try one hero, or repeat the flag to select several.
Reruns skip existing files unless you pass `--refresh`. Use `?still=1` offline
if you downloaded only images. Missing files redirect to Valve's CDN. The
fullscreen font uses Google Fonts with system fallbacks.

Assets and OpenDota responses use `$XDG_CACHE_HOME/servujatkot` (default
`~/.cache/servujatkot`) or `%LOCALAPPDATA%\servujatkot` on Windows.
Set `SERVUJATKOT_CACHE_DIR` for a custom directory. Player data under
`players/` is grouped by history window and account ID. New server processes
reuse results under six hours old. Delete that subdirectory to clear the
disk cache.

### 6. Check the config against the current client

Do this once, and again after big Dota patches. Start Dota, press F11, quit,
then run:

```sh
servujatkot dota lint-log
```

Look for `servujatkot: cast config loaded` in `game/dota/console.log`.
The linter flags recognized unknown-command and cheat-protection messages.
It can miss errors. See [testing](docs/TESTING.md) before updating
[casting.toml](configs/dota/casting.toml).

## GSI token and network access

Keep the default `127.0.0.1:3000` bind for a single PC. A token is optional.
To require one, run both commands in the same shell with Dota closed.

```sh
export SERVUJATKOT_TOKEN="$(openssl rand -hex 16)"
servujatkot dota install
servujatkot serve
```

Save the generated value privately for future server starts and reinstalls.
Both commands also accept `--token`. The installer writes the token into
the GSI cfg. A missing or mismatched token on a GSI POST returns HTTP 401
and increments the rejection count on `/control`.

The server strips `auth` before saving, recording or returning the payload
through `/api/dota/state`. Names and account IDs remain visible there.

**Two PCs on a trusted LAN** require a GSI token and a separate operator
password. Set the same `SERVUJATKOT_TOKEN` on both PCs. Set
`SERVUJATKOT_CONTROL_PASSWORD` only on the server. Replace `SERVER_IP`
with its LAN address.

1. On the Dota PC run `servujatkot dota install --uri http://SERVER_IP:3000/gsi/dota`.
2. On the server run `servujatkot serve --bind SERVER_IP:3000`.
3. Open `http://SERVER_IP:3000/control` as `operator` with the control
   password. This also protects team edits, corrections, reset and the state API.

OBS pages need no login. Restrict access to the participating machines.
The server uses plain HTTP, including for browser Basic authentication.
Keep it off public networks.

## Your settings, and uninstalling

Dota saves console changes on exit. The installer reads Steam userdata
and records original settings and binds in `servujatkot_snapshot.json`.
Reinstalling adds new entries and preserves existing ones. F9 restores
recorded values even for settings removed from the TOML. Missing convars use TOML `play`
fallbacks where available. The plan warns about values that will remain
at casting settings. Keys with no saved binding are unbound on restore.

Press **F9**, quit Dota and review the removal plan before uninstalling.

```sh
servujatkot dota uninstall --dry-run
servujatkot dota uninstall
```

With a snapshot and saved settings available, uninstall blocks on differences
in restorable settings and non-switch binds. Review differences before using
`--force`, which leaves them in place. After removal, run the printed
console commands in Dota to restore the switch keys. If the snapshot names a missing account,
uninstall stops unless forced. Without a usable snapshot or original account
the comparison and switch-key instructions are skipped.

Uninstall removes the generated files, snapshot, backup and managed block.
It preserves other autoexec edits. Copy the backup first if you need it.

## What gets written

In `<dota 2 beta>/game/dota/cfg/`:

- `servujatkot_cast.cfg` and `servujatkot_play.cfg`
- `servujatkot_snapshot.json`
- `gamestate_integration/gamestate_integration_servujatkot.cfg`
- a marked block in `autoexec.cfg` binding the switch keys. A nonempty original is
  backed up once to `autoexec.cfg.servujatkot-backup`. Use `--cast-key` /
  `--play-key` to pick other keys.

To change the casting config, copy `configs/dota/casting.toml`, edit it, and
run `servujatkot dota install --config yours.toml`. Preview the cast cfg with
`servujatkot dota cfg --config yours.toml`. Adding `--play` previews TOML
fallbacks with an empty snapshot. The installer rejects unknown TOML fields,
duplicate settings, and conflicting switch, bind or camera keys.

## Releases

After Linux and Windows CI and both builds succeed, a pushed `v*` tag publishes a GitHub release
with `servujatkot-linux-x86_64` (musl) and `servujatkot-windows-x86_64.exe`
(MSVC), plus `SHA256SUMS`. On Linux, make the downloaded file executable and name it
`servujatkot` on your PATH. Running `gh workflow run release.yml --ref main`
produces workflow artifacts only, retained for 14 days.

Hero data comes from [odota/dotaconstants](https://github.com/odota/dotaconstants) (MIT); see `data/dota/NOTICE`.
