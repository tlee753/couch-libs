# Couch Libs

A fill-in-the-blank party game for the living room, for 3 to 12 players. A TV
shows the prompts, answers and scores, and everyone writes and votes from their
phone.

![A matchup being revealed on the TV](docs/screenshots/tv-reveal.png)

<p>
  <img src="docs/screenshots/phone-answer.png" alt="Answering a prompt on a phone" width="300">
  <img src="docs/screenshots/phone-vote.png" alt="Handing out 3 votes in the final round on a phone" width="300">
</p>

![Scores between rounds: before this round, plus what each player gained](docs/screenshots/tv-scores.png)

![Final round results with 12 players](docs/screenshots/tv-final.png)

## How a game goes

1. **Regular rounds** (2 by default). Everyone gets two prompts, and each
   prompt goes to two players. You have 80 seconds to answer both.
2. **Voting.** The matchups come up on the TV one at a time, without names.
   Everyone except the two authors votes for the funnier answer (20 seconds).
   Then the TV shows who wrote what and the points.
3. **Scores** are shown after each round as a bar chart: each player's score
   before the round, plus what they gained in it. Players can also tap their points
   on their phone at any time to see the live scoreboard, or tap their name to
   change it.
4. **Final round** (can be turned off). Everyone answers the same prompt
   (40 seconds). Then everyone gets **3 votes** to hand out: put all three on
   one answer, or spread them around. You can't vote for your own, and you can
   take a vote back and move it until voting closes.

### Settings

The host sets these in the lobby, on the TV or on their phone:

- **Rounds**: 1 to 5 regular rounds.
- **Final round**: on or off.
- **Double points each round**: off by default. When on, each regular round
  is worth twice the one before: round 1 ×1, round 2 ×2, round 3 ×4, and so on.
- **Answer time**: 30 to 180 seconds for both prompts, or **No timer**. The
  other timers follow it: voting gets a quarter (at least 10 seconds) and the
  final round's answer gets half. With no timer, answering and voting end when
  everyone's done or when the host presses **Next**.

### Scoring

| | Regular rounds | Final round |
|---|---|---|
| Votes | 1,000 split by vote share | 500 per vote |
| More votes than the other answer | +100 | +500 for the most votes (no ties) |
| **Clean sweep**: every vote | +250 | +1,500 (votes from at least 2 people) |
| **Safety answer** (time ran out) | half points | half points |
| **Jinx**: both wrote the same thing | 0 each | |

With **Double points each round** on, the regular-round numbers are ×2 in
round 2, ×4 in round 3, and so on.

Matching answers are compared ignoring case, spaces and punctuation.

**Safety answers:** when answering ends, anyone who didn't answer gets a stock
answer (like "A sternly worded letter") from `SAFETY` in `src/prompts.rs`. It's
voted on like any other answer and isn't marked until the reveal, but it only
earns half points.

## Run

```sh
cargo run --release          # or PORT=8080 cargo run --release
```

The server prints two URLs:

- **TV**: `http://<your-lan-ip>:4000/`. Open this on the TV or a laptop.
- **Players**: `http://<your-lan-ip>:4000/play`, or scan the QR code on the TV.

Everyone has to be on the same network. When everyone has joined, press
**Start game** on the TV.

The TV page also works on a phone or narrow window, if someone opens it there.

### Host controls

The TV is the host, and so is the first player to join: they get the settings
and the **Start** button on their phone, and during the game a bar at the
bottom of their phone with **Pause** and **Next**.

- **⏸ Pause / ▶ Resume** stops the clock.
- **Next ▶** skips the rest of the current timer.
- **New game** goes back to the lobby. Players who are still connected stay in.
- In the lobby, click a player's name to remove them.

## Windows

Build a Windows exe from Linux (needs the MinGW-w64 cross compiler, e.g.
`mingw-w64-gcc` on Arch):

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# -> target/x86_64-pc-windows-gnu/release/couch-libs.exe
```

`couch-libs.exe` is a single file with nothing to install. It works like
Couch Hex: no console window, the TV page opens in your browser, and a tray icon
has **Open table**, **Open player page** and **Save and quit**. Allow it through
Windows Firewall on **private** networks so phones can connect.

## Saving

The game saves itself to `couch-libs-save.json` (in the folder you run from)
a moment after every change, and again when you stop the server with Ctrl-C.
Start the server again and the game picks up where it left off, paused so
nobody's timer runs out while phones reconnect. Press **Resume** on the TV.

- Use a different file: `SAVE_FILE=friday.json cargo run --release`
- If a save file can't be read, it's renamed to `*.json.bad` and a fresh game
  starts.

Phones remember their seat in `localStorage`, so reloading or locking the
phone just reconnects. If a phone dies mid-game, open `/play` on another
device and tap **I'm <name>** to take over the offline player's seat.

## How it works

- `src/game.rs`: all the rules. Player and TV actions go through `Game::apply`,
  and `Game::tick` runs the timers and moves on once everyone's done.
  `Game::view` builds the JSON each screen gets. Answers stay hidden from
  other screens until voting, and authors stay hidden until the reveal.
- `src/prompts.rs`: the prompt bank (203 regular prompts, 45 final ones).
  Write `{player}` in a prompt to have a random player's name dropped in
  ("What {player} is secretly famous for"). In a regular round it's never
  one of the two people answering that prompt.
  Prompts don't repeat until the bank runs out. Add your own here.
- `src/main.rs`: axum web server, one WebSocket per screen, a timer task and
  autosave.
- `static/`: plain HTML/JS/CSS, compiled into the binary (`include_str!`), so
  **rebuild after editing them**.

### Pairing

Players are seated around a random circle, and each prompt goes to two
neighbors. Everyone gets exactly two prompts, against two different
opponents. Each round tries to avoid repeating the last round's pairs, and the voting
order tries to keep anyone from appearing in back-to-back matchups.

## Test

```sh
cargo test --release
```

Bots play full games at every player count from 3 to 12, with some missing
answers and random votes. Other tests cover sweeps, jinxes, forfeits, pausing,
and that answers don't leak to other screens.

## License

GPL-3.0. See [LICENSE](LICENSE).
