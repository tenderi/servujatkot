# Design

## Shape

One Rust binary runs on the casting PC. Releases target Linux musl and
Windows MSVC on x86-64. Windows checks Steam's registry entry and the
Program Files roots, and queries `tasklist.exe` for `dota2.exe`. Linux checks
`/proc`. Set `SERVUJATKOT_STEAM_DIR` to search one specific Steam root.

- **CLI subcommands per game** (`servujatkot dota …`, later `servujatkot cs …`)
  for one-off jobs: installing configs and the GSI cfg into the game, linting logs.
- **`serve`**: an axum HTTP server on `127.0.0.1:3000`. It accepts game-state
  POSTs from the game client and serves the overlays as OBS browser sources,
  plus a `/control` page for the operator.

Cargo embeds CSS, JavaScript, fonts, theme illustrations, TOML and JSON. There is no separate
frontend build. Maud renders the initial page. Each live view subscribes to
`/dota/draft/events` via EventSource. The server renders on connection,
accepted GSI posts, operator edits, completed player lookups and one-second
ticks for countdowns and stale feeds. A shared `OnceLock` holds the parsed draft and
player assignments until the data changes. Each stream
drops consecutive identical fragments. `static/overlay.js` compares children
by position and updates changed nodes and attributes so existing hero art
and animations survive timer ticks.

The latest payload, team overrides, counters and lookup cache live in memory.
`serve --record FILE` optionally appends sampled JSON lines to disk. See
[recording and replay](TESTING.md#inspect-a-recording).

## Dota 2

### Casting config

The original [pimpcasting](https://github.com/Pimpmuckl/pimpcasting) (v0.7.1,
2020) is unlicensed, so nothing here is copied from it. Our config was written
fresh with slower camera movement, disabled edge pan, assisted camera on
MOUSE4 or SHIFT, and separate cast and play cfgs.

[casting.toml](../configs/dota/casting.toml) defines settings, binds, camera
spots and extra console commands. Settings have a cast value and may have
a play fallback. All `checked` dates are blank. Verify the cast marker and
run `dota lint-log` against a real console log before dating a setting.
The rejection patterns still need validation against client output. The
four camera spots lack coordinates and keys, so they generate no binds.

### Installer

`dota/install.rs` searches the Steam roots (native, `~/.steam` links, Flatpak,
Snap) and every library in `libraryfolders.vdf`, deduplicating by canonical
path. It **never picks a folder silently**: a discovered folder is shown for
confirmation, and if there are several the user chooses. An explicit `--dota-dir` or
`SERVUJATKOT_DOTA_DIR` bypasses discovery and is required for `--yes`.
The installer validates the TOML and key assignments before planning.
Planning resolves any autoexec symlink. A dry run prints the plan. Applying
it stages replacements and backups beside each destination.
Each rename is atomic. If a change fails, earlier changes roll back in reverse
order. A process kill or power loss can still interrupt the multi-file update.
Uninstall removes the managed block and preserves other autoexec edits.

### Restoring the player's settings

Dota persists console changes on exit. Both installer commands check for a
running `dota2` process before reading settings. The first install uses the Steam account
with the newest `userdata/<account>/570/local/cfg/user_convars_0_slot0.vcfg`,
independently of the chosen game folder. The snapshot pins that directory.
An unavailable original account blocks reinstallation and requires `--force`
for removal. Initial installs without userdata require `--allow-missing-userdata`.

`src/dota/saved.rs` reads `user_convars_0_slot0.vcfg`, `machine_convars.vcfg`
and `user_keys_0_slot0.vcfg`. These Steam Cloud files are read-only to
servujatkot.

Install extends `servujatkot_snapshot.json` without overwriting existing
entries. The installed play cfg restores recorded binds and convars even after
a setting disappears from the config. Missing binds become unbound. For missing convars the
snapshot records a TOML fallback if available. Otherwise the play cfg
leaves the casting value in place. The standalone `dota cfg --play` preview
uses an empty snapshot.

Uninstall compares restorable settings and non-switch binds only when it
has both a snapshot and userdata. Differences block removal unless forced.
The switch keys remain available to run the play cfg, so uninstall prints
their restore commands after applying a checked plan. It removes the
snapshot and autoexec backup along with the cfgs and managed block.

### Game State Integration

The client reads `game/dota/cfg/gamestate_integration/gamestate_integration_*.cfg`
at startup and POSTs JSON to its `uri`. While **spectating** (DotaTV, a lobby
broadcaster slot, or a replay) it includes every player and a `draft` block.
While playing, it includes only your own hero, so overlays need a spectator
client.

Draft fields, confirmed by a capture on 2026-10-29: `activeteam` (2 = Radiant,
3 = Dire, 0 before the draft starts), `pick` (bool), `activeteam_time_remaining`,
`radiant_bonus_time`, `dire_bonus_time`, and `team2` / `team3`, each holding
`home_team`, `pickN_id` / `pickN_class` (N = 0–4) and `banN_id` / `banN_class`
(N = 0–6). The capture came from a replay, so replays work for testing. League
matches also carry a `league` block with the event `name`, `series_type`
(`bo3`), and `radiant` / `dire` objects (`name`, `team_tag`, `series_wins`).

`data/dota/sample_draft.json` is a trimmed real capture (PARIVISION vs Team
Yandex, mid-draft) with a test `auth` token added. It powers the tests and the
`/demo` pages.

### Overlays

The program source follows `broadcast::Show` in memory. Fixed sources follow
their own scene. Both use the same render path for initial HTML and subsequent
events. Language and theme query parameters override the operator's settings
and carry over to the event stream. Game only sends an empty transparent
wrapper. Demo pages use a sample frame without opening a stream.

Series and lineup edits affect presentation without modifying recorded GSI.
Spotlights show up to three most-played heroes with win rates from five
games onward. Manual names can reuse a matching player's history on that
side. The victory scene uses the operator selection or an explicit
`map.win_team` of `radiant` or `dire`. A score lead alone never picks a winner.

Each draft view (`overlay::View`) renders the same data: `Bar` is the lower third,
`Full` the 1920×1080 scene (`static/draft-full.css`). The scene uses Valve's
animated hero renders (WebM with alpha, ~3–5 MB each, square 1440 px) and
uses PNG renders with `?still=1`. Names typed on `/control`
override the corresponding league name and hide its tag. Clearing the field
restores the league data. Demo pages read overrides on load and use bundled
stats even when live lookups are disabled.

`src/server/corrections.rs` applies slot overrides to the parsed draft only.
Manual players and occupied slots are excluded from guesses. Reset clears
the live match and corrections but keeps cached histories. After three missed
10-second heartbeats the live draft hides. The browser also hides the overlay
after 30 seconds of SSE connection errors.

### Who plays each pick

`src/dota/players.rs` reads spectator names and account IDs from `player`.
A matching `hero.<team>.<playerN>.id` takes precedence over a guess.
The sample ends mid-draft, before those IDs are assigned.

For each nonzero account ID, the server fetches
`api.opendota.com/api/players/{id}/heroes` in the background with a
User-Agent. The default is all time. Positive `--player-days N` adds
`?date=N`. Up to four lookups run at once. Successful responses stay in memory
until restart. A new process can reuse disk entries younger than six hours,
keyed by days and account ID. Packets retry failures after 60 seconds,
doubling the delay to a maximum of 15 minutes. `--no-player-stats` skips
both network and disk lookup.

The guess gives each player at most one hero and
picks the assignment with the most total games on the drafted heroes.
Heroes nobody has played get no name, and the win rate shows from 5 games up.

Amateur players may lack public history. Whether private lobby games
count and when the client reports hero assignments still need live checks.
`data/dota/sample_player_heroes.json` supplies the demo players' stats.

### Access and recording

The default bind is loopback. `--token` or `SERVUJATKOT_TOKEN` checks
`auth.token` on `POST /gsi/dota`. Mismatches return 401 and increment the
rejection count before recording or updating live state. The handler removes
top-level `auth` before retaining state. The recorder also strips it.
Outside loopback, a separate operator password protects controls and
`GET /api/dota/state` via HTTP Basic authentication. Browser form posts
with a mismatched origin are rejected. OBS pages remain open. See
[network limits](../README.md#gsi-token-and-network-access).

### Hero data

`data/dota/heroes.json` is a trimmed copy of dotaconstants' `build/heroes.json`
(id, internal name, display name, primary attribute). To refresh it after a new
hero:

```sh
curl -sL https://raw.githubusercontent.com/odota/dotaconstants/master/build/heroes.json \
| python3 -c 'import json,sys; h=json.load(sys.stdin); json.dump([{"id":v["id"],"class":v["name"].removeprefix("npc_dota_hero_"),"name":v["localized_name"],"attr":v["primary_attr"]} for v in sorted(h.values(),key=lambda v:v["id"])],sys.stdout,indent=0,ensure_ascii=False)' \
> data/dota/heroes.json
```

`src/cache.rs` serves known hero filenames from the user cache with byte
range support and redirects misses to Valve. `dota cache-heroes` downloads
the selected art explicitly, checks the file signatures and stages writes
before replacing existing files.

## Roadmap

Dota 2, roughly in order:
1. Check the casting config against a live client; calibrate camera spots.
2. Capture the end of a draft to check hero assignment timing.
3. In-game top bar (kills, net worth lead, clock) from the same feed.
4. Player cams overlay: the hero and items of the selected player.
5. Roshan/Aegis and buyback timers.

Other games:
- **Counter-Strike 2** has GSI too (`csgo/cfg/gamestate_integration_*.cfg`,
  same POST model). It would add `src/cs/` and a `/gsi/cs` route next to Dota's,
  reusing the server, overlay page shell and SSE plumbing. Spectator configs
  (`spec_*` convars, `cl_draw_only_deathnotices`, and so on) would follow the
  same TOML → cfg pattern.
