//! Game state and rules. All changes go through `Game::apply` (player and TV
//! actions) or `Game::tick` (timers and "everyone's done"), which return an
//! error message when something isn't allowed.
//!
//! Flow: Lobby → round 1 (Answer → Vote/Reveal per matchup → Scores) →
//! more rounds like it, as many as the settings say → the
//! final round if it's on (FinalAnswer → FinalVote → FinalReveal) → GameOver.
//!
//! Time is passed in as milliseconds since the Unix epoch, so tests can drive
//! the clock.

use crate::prompts;
use rand::seq::{IndexedRandom, SliceRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Player colors, in the order the picker shows them.
pub const COLORS: [&str; 12] = [
    "#ff4d6d", // red
    "#ff8c1a", // orange
    "#ffd23f", // yellow
    "#7bd84a", // green
    "#1fc8a5", // teal
    "#3fa7ff", // sky
    "#5b6cff", // indigo
    "#a45bff", // purple
    "#ff5bd1", // pink
    "#f0f0f0", // white
    "#c08457", // tan
    "#8a99a8", // slate
];
pub const MIN_PLAYERS: usize = 3;
pub const MAX_PLAYERS: usize = 12;
const MAX_NAME: usize = 16;
pub const MAX_ANSWER: usize = 80;

// Settings limits. The answer time sets the other timers: the final round
// gets half of it, and voting a quarter (at least 10 seconds).
pub const MAX_ROUNDS: u8 = 5;
pub const MIN_ANSWER_SECS: u32 = 30;
pub const MAX_ANSWER_SECS: u32 = 180;
// These don't change with the settings.
const REVEAL_SECS: u64 = 8;
const SCORES_SECS: u64 = 12;
const FINAL_REVEAL_SECS: u64 = 20;

// Scoring for the regular rounds; doubled every round if that setting is on
// (round 1 ×1, round 2 ×2, round 3 ×4, …).
/// Split between the two answers by share of the votes.
const POT: u32 = 1000;
/// For getting more votes than the other answer.
const WIN_BONUS: u32 = 100;
/// For getting every vote (the other answer got none).
const SWEEP_BONUS: u32 = 250;
/// When the other player didn't answer: no vote, just these points.
const FORFEIT_POINTS: u32 = 500;

/// Points for a safety answer are divided by this.
const SAFETY_DIVISOR: u32 = 2;

// Final round scoring.
/// Votes each player gets to hand out; they can stack them on one answer.
pub const FINAL_VOTES: usize = 3;
const FINAL_VOTE_POINTS: u32 = 500;
/// For the most votes, if nobody ties.
const FINAL_WIN_BONUS: u32 = 500;
/// For getting every vote, from at least two people.
const FINAL_SWEEP_BONUS: u32 = 1500;

type R = Result<(), String>;

fn err<T>(msg: &str) -> Result<T, String> {
    Err(msg.to_string())
}

#[derive(Serialize, Deserialize)]
pub struct Player {
    pub name: String,
    pub color: String,
    pub token: String,
    pub score: u32,
}

/// Chosen in the lobby by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Regular rounds (two prompts each), 1 to `MAX_ROUNDS`.
    pub rounds: u8,
    /// Whether the everyone-answers-one-prompt round comes at the end.
    pub final_round: bool,
    /// Seconds to answer both prompts of a regular round. 0 means no timers:
    /// answering and voting wait for everyone, or for the host's Next.
    pub answer_secs: u32,
    /// Double the regular-round points every round: ×1, ×2, ×4, …
    pub double_points: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { rounds: 2, final_round: true, answer_secs: 80, double_points: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Phase {
    Lobby,
    /// Regular rounds: everyone answers their two prompts.
    Answer,
    /// Everyone but the two authors votes on matchup `idx`.
    Vote { idx: usize },
    /// Who wrote what, the votes and the points for matchup `idx`.
    Reveal { idx: usize },
    /// Leaderboard after round 1 or 2.
    Scores,
    FinalAnswer,
    FinalVote,
    FinalReveal,
    GameOver,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    /// `side` got more votes; `sweep` if the other side got none.
    Win { side: usize, sweep: bool },
    Tie,
    /// Both wrote the same thing: no vote, no points.
    Jinx,
    /// Only `side` answered.
    Forfeit { side: usize },
    NoAnswers,
}

/// One prompt, answered by two players and voted on by everyone else.
#[derive(Clone, Serialize, Deserialize)]
pub struct Matchup {
    pub prompt: String,
    pub authors: [usize; 2],
    pub answers: [Option<String>; 2],
    /// Sides whose answer is a stand-in because time ran out (half points).
    #[serde(default)]
    pub safety: [bool; 2],
    /// Voters for each side.
    pub votes: [Vec<usize>; 2],
    pub points: [u32; 2],
    pub outcome: Option<Outcome>,
}

impl Matchup {
    fn new(prompt: String, a: usize, b: usize) -> Self {
        Matchup {
            prompt,
            authors: [a, b],
            answers: [None, None],
            safety: [false, false],
            votes: [vec![], vec![]],
            points: [0, 0],
            outcome: None,
        }
    }

    fn side_of(&self, p: usize) -> Option<usize> {
        self.authors.iter().position(|&a| a == p)
    }

    /// Both answered, with different answers.
    fn needs_vote(&self) -> bool {
        match (&self.answers[0], &self.answers[1]) {
            (Some(a), Some(b)) => !jinx(a, b),
            _ => false,
        }
    }

    fn voted(&self, p: usize) -> Option<usize> {
        (0..2).find(|&s| self.votes[s].contains(&p))
    }
}

/// The last round: one prompt for everyone.
#[derive(Clone, Serialize, Deserialize)]
pub struct Final {
    pub prompt: String,
    /// Indexed by player.
    pub answers: Vec<Option<String>>,
    /// Players whose answer is a stand-in because time ran out (half points).
    #[serde(default)]
    pub safety: Vec<bool>,
    /// Each player's votes, up to `FINAL_VOTES`, as the authors they went to
    /// (an author appears more than once when votes are stacked).
    #[serde(deserialize_with = "ballots")]
    pub votes: Vec<Vec<usize>>,
    /// Authors of the answers in the order they're shown, so the screen
    /// position doesn't give away who wrote what.
    pub order: Vec<usize>,
    pub points: Vec<u32>,
    pub winners: Vec<usize>,
    pub sweep: Option<usize>,
}

impl Final {
    /// Answers a player can vote for: every answer but their own.
    fn choices(&self, p: usize) -> usize {
        self.order.iter().filter(|&&a| a != p).count()
    }

    /// Votes per author.
    fn tally(&self) -> Vec<usize> {
        let mut tally = vec![0; self.answers.len()];
        for &a in self.votes.iter().flatten() {
            tally[a] += 1;
        }
        tally
    }
}

/// Final-round votes, also reading saves from when each player had one vote
/// (`null` or an author) instead of a list.
fn ballots<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Vec<usize>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Ballot {
        Many(Vec<usize>),
        One(Option<usize>),
    }
    Ok(Vec::<Ballot>::deserialize(d)?
        .into_iter()
        .map(|b| match b {
            Ballot::Many(v) => v,
            Ballot::One(o) => o.into_iter().collect(),
        })
        .collect())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Join {
        name: String,
        /// One of `COLORS`; omitted means "first free one".
        #[serde(default)]
        color: Option<String>,
    },
    /// Take over a disconnected player's seat (e.g. their phone died).
    Claim { seat: usize },
    Leave,
    /// Change your name, any time (even mid-game).
    Rename { name: String },
    // Host actions: from the TV, or from the first player's phone.
    Start,
    /// Change any of the settings; fields left out stay as they are.
    SetSettings {
        #[serde(default)]
        rounds: Option<u8>,
        #[serde(default)]
        final_round: Option<bool>,
        #[serde(default)]
        answer_secs: Option<u32>,
        #[serde(default)]
        double_points: Option<bool>,
    },
    Kick { seat: usize },
    /// Skip the rest of the current timer.
    Next,
    Pause,
    Resume,
    NewGame,
    // Player actions.
    /// Answer matchup `idx` (regular rounds).
    Answer { idx: usize, text: String },
    FinalAnswer { text: String },
    /// Vote for side 0 or 1 of the current matchup.
    Vote { side: usize },
    /// Give one of your final-round votes to position `slot` in the answer list.
    FinalVote { slot: usize },
    /// Take back one of the votes you gave to `slot`.
    FinalUnvote { slot: usize },
}

#[derive(Serialize, Deserialize)]
pub struct Game {
    pub players: Vec<Player>,
    pub phase: Phase,
    /// Regular rounds count from 1; the final round is one past the last.
    pub round: u8,
    #[serde(default)]
    pub settings: Settings,
    pub matchups: Vec<Matchup>,
    #[serde(rename = "final")]
    pub last: Option<Final>,
    /// When the current phase ends (ms since the epoch), if it's timed.
    deadline: Option<u64>,
    /// Time left (ms) while paused; `deadline` is None then.
    paused: Option<u64>,
    /// Scores when the round started, to show what each player gained.
    round_start: Vec<u32>,
    /// Prompts already used, so they don't come up again soon.
    used: HashSet<String>,
    /// Open websocket count per player token. Not saved: on load, everyone
    /// starts offline and their phones reconnect with their stored token.
    #[serde(skip)]
    pub online: HashMap<String, u32>,
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// The same answer, give or take case, spaces and punctuation.
fn jinx(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}

/// `pot * share / total`, rounded to the nearest point.
fn share(pot: u32, share: usize, total: usize) -> u32 {
    ((pot as u64 * share as u64 * 2 + total as u64) / (total as u64 * 2)) as u32
}

fn clean_answer(text: &str) -> Result<String, String> {
    let t: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = t.chars().take(MAX_ANSWER).collect();
    if t.is_empty() {
        return err("Write something first");
    }
    Ok(t)
}

impl Default for Game {
    fn default() -> Self {
        Self::new()
    }
}

impl Game {
    pub fn new() -> Self {
        Game {
            players: vec![],
            phase: Phase::Lobby,
            round: 0,
            settings: Settings::default(),
            matchups: vec![],
            last: None,
            deadline: None,
            paused: None,
            round_start: vec![],
            used: HashSet::new(),
            online: HashMap::new(),
        }
    }

    pub fn set_online(&mut self, token: &str, delta: i32) {
        let n = self.online.entry(token.to_string()).or_insert(0);
        *n = (*n as i32 + delta).max(0) as u32;
    }

    fn connected(&self, p: usize) -> bool {
        self.online.get(&self.players[p].token).copied().unwrap_or(0) > 0
    }

    /// After loading a save: everyone's phone is offline for a moment, so
    /// pause any running timer instead of letting it run out.
    pub fn resume_after_load(&mut self, now: u64) {
        if let Some(d) = self.deadline.take() {
            self.paused = Some(d.saturating_sub(now).max(15_000));
        }
    }

    // ------------------------------------------------------------ actions

    /// Tidy a name (spaces, length) and make sure nobody else (but `me`) has it.
    fn check_name(&self, name: &str, me: Option<usize>) -> Result<String, String> {
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let name: String = name.chars().take(MAX_NAME).collect();
        if name.is_empty() {
            return err("Enter a name");
        }
        let taken = self
            .players
            .iter()
            .enumerate()
            .any(|(i, p)| Some(i) != me && p.name.to_lowercase() == name.to_lowercase());
        if taken {
            return err("Someone already has that name");
        }
        Ok(name)
    }

    pub fn apply(&mut self, token: Option<&str>, action: Action, now: u64) -> R {
        let me = token.and_then(|t| self.players.iter().position(|p| p.token == t));
        // The TV, or the first player's phone (so a game can run without a TV remote).
        let host = token.is_none() || me == Some(0);
        let host_only = || if host { Ok(()) } else { err("Only the TV or the first player can do that") };
        match action {
            Action::Join { name, color } => {
                let Some(token) = token else {
                    return err("Only player devices can join");
                };
                let name = self.check_name(&name, me)?;
                let taken = |c: &str| {
                    self.players
                        .iter()
                        .enumerate()
                        .any(|(i, p)| Some(i) != me && p.color == c)
                };
                if let Some(c) = &color {
                    if !COLORS.contains(&c.as_str()) {
                        return err("That's not one of the colors");
                    }
                    if taken(c) {
                        return err("Someone else already has that color");
                    }
                }
                if let Some(i) = me {
                    if !matches!(self.phase, Phase::Lobby) {
                        return err("Names and colors can only change before the game starts");
                    }
                    self.players[i].name = name;
                    if let Some(c) = color {
                        self.players[i].color = c;
                    }
                    return Ok(());
                }
                if !matches!(self.phase, Phase::Lobby) {
                    return err("A game is in progress. Wait for the next one, or take over an offline player's seat");
                }
                if self.players.len() >= MAX_PLAYERS {
                    return err("The game is full");
                }
                let color = match color {
                    Some(c) => c,
                    None => COLORS
                        .iter()
                        .find(|c| !taken(c))
                        .map(|c| c.to_string())
                        .unwrap_or_default(),
                };
                self.players.push(Player { name, color, token: token.to_string(), score: 0 });
                Ok(())
            }
            Action::Claim { seat } => {
                let Some(token) = token else {
                    return err("Only player devices can take a seat");
                };
                if me.is_some() {
                    return err("You already have a seat");
                }
                if seat >= self.players.len() {
                    return err("No such seat");
                }
                if self.connected(seat) {
                    return err("That player is still connected");
                }
                self.players[seat].token = token.to_string();
                Ok(())
            }
            Action::Rename { name } => {
                let Some(p) = me else { return err("Join the game first") };
                self.players[p].name = self.check_name(&name, me)?;
                Ok(())
            }
            Action::Leave => {
                let Some(p) = me else { return err("You're not in the game") };
                if !matches!(self.phase, Phase::Lobby) {
                    return err("You can only leave before the game starts");
                }
                self.players.remove(p);
                Ok(())
            }
            Action::Kick { seat } => {
                host_only()?;
                if !matches!(self.phase, Phase::Lobby) {
                    return err("Players can only be removed before the game starts");
                }
                if seat >= self.players.len() {
                    return err("No such player");
                }
                self.players.remove(seat);
                Ok(())
            }
            Action::SetSettings { rounds, final_round, answer_secs, double_points } => {
                host_only()?;
                if !matches!(self.phase, Phase::Lobby) {
                    return err("Settings can only change before the game starts");
                }
                if let Some(r) = rounds {
                    if !(1..=MAX_ROUNDS).contains(&r) {
                        return err("Pick 1 to 5 rounds");
                    }
                    self.settings.rounds = r;
                }
                if let Some(f) = final_round {
                    self.settings.final_round = f;
                }
                if let Some(d) = double_points {
                    self.settings.double_points = d;
                }
                if let Some(s) = answer_secs {
                    if s != 0 && !(MIN_ANSWER_SECS..=MAX_ANSWER_SECS).contains(&s) {
                        return err("Answer time must be 30 to 180 seconds, or off");
                    }
                    self.settings.answer_secs = s;
                }
                Ok(())
            }
            Action::Start => {
                host_only()?;
                if !matches!(self.phase, Phase::Lobby) {
                    return err("The game has already started");
                }
                if self.players.len() < MIN_PLAYERS {
                    return err("Need at least 3 players");
                }
                for p in &mut self.players {
                    p.score = 0;
                }
                self.start_round(1, now);
                Ok(())
            }
            Action::Next => {
                host_only()?;
                if matches!(self.phase, Phase::Lobby | Phase::GameOver) {
                    return err("Nothing to skip");
                }
                self.paused = None;
                self.advance(now);
                Ok(())
            }
            Action::Pause => {
                host_only()?;
                let Some(d) = self.deadline.take() else {
                    return err("There's no timer running");
                };
                self.paused = Some(d.saturating_sub(now));
                Ok(())
            }
            Action::Resume => {
                host_only()?;
                let Some(left) = self.paused.take() else {
                    return err("The game isn't paused");
                };
                self.deadline = Some(now + left);
                self.tick(now);
                Ok(())
            }
            Action::NewGame => {
                host_only()?;
                // Drop players whose phones are gone; keep the rest in the lobby.
                let online = &self.online;
                self.players
                    .retain(|p| online.get(&p.token).copied().unwrap_or(0) > 0);
                for p in &mut self.players {
                    p.score = 0;
                }
                self.phase = Phase::Lobby;
                self.round = 0;
                self.matchups.clear();
                self.last = None;
                self.deadline = None;
                self.paused = None;
                self.round_start.clear();
                Ok(())
            }
            Action::Answer { idx, text } => {
                let Some(p) = me else { return err("Join the game first") };
                if self.phase != Phase::Answer {
                    return err("It's not time to answer");
                }
                let Some(m) = self.matchups.get_mut(idx) else {
                    return err("No such prompt");
                };
                let Some(side) = m.side_of(p) else {
                    return err("That prompt isn't yours");
                };
                if m.answers[side].is_some() {
                    return err("You already answered that one");
                }
                m.answers[side] = Some(clean_answer(&text)?);
                self.tick(now);
                Ok(())
            }
            Action::FinalAnswer { text } => {
                let Some(p) = me else { return err("Join the game first") };
                if self.phase != Phase::FinalAnswer {
                    return err("It's not time to answer");
                }
                let f = self.last.as_mut().unwrap();
                if f.answers[p].is_some() {
                    return err("You already answered");
                }
                f.answers[p] = Some(clean_answer(&text)?);
                self.tick(now);
                Ok(())
            }
            Action::Vote { side } => {
                let Some(p) = me else { return err("Join the game first") };
                let Phase::Vote { idx } = self.phase else {
                    return err("It's not time to vote");
                };
                if side > 1 {
                    return err("No such answer");
                }
                let m = &mut self.matchups[idx];
                if m.side_of(p).is_some() {
                    return err("You can't vote on your own matchup");
                }
                // Changing your mind is fine until voting closes.
                for v in &mut m.votes {
                    v.retain(|&x| x != p);
                }
                m.votes[side].push(p);
                self.tick(now);
                Ok(())
            }
            Action::FinalVote { slot } => {
                let Some(p) = me else { return err("Join the game first") };
                if self.phase != Phase::FinalVote {
                    return err("It's not time to vote");
                }
                let f = self.last.as_mut().unwrap();
                let Some(&author) = f.order.get(slot) else {
                    return err("No such answer");
                };
                if author == p {
                    return err("You can't vote for your own answer");
                }
                if f.votes[p].len() >= FINAL_VOTES {
                    return err("You've used all your votes. Take one back to move it");
                }
                f.votes[p].push(author);
                self.tick(now);
                Ok(())
            }
            Action::FinalUnvote { slot } => {
                let Some(p) = me else { return err("Join the game first") };
                if self.phase != Phase::FinalVote {
                    return err("It's not time to vote");
                }
                let f = self.last.as_mut().unwrap();
                let Some(&author) = f.order.get(slot) else {
                    return err("No such answer");
                };
                let Some(i) = f.votes[p].iter().position(|&a| a == author) else {
                    return err("You haven't voted for that one");
                };
                f.votes[p].remove(i);
                Ok(())
            }
        }
    }

    // ------------------------------------------------------------- flow

    fn secs(&self, phase: Phase) -> Option<u64> {
        let answer = self.settings.answer_secs as u64;
        let vote = (answer / 4).max(10);
        // Answering and voting have no limit when the timer is off.
        let timed = |s: u64| (answer > 0).then_some(s);
        match phase {
            Phase::Lobby | Phase::GameOver => None,
            Phase::Answer => timed(answer),
            Phase::FinalAnswer => timed(answer / 2),
            Phase::Vote { .. } => timed(vote),
            Phase::FinalVote => timed(vote * 3 / 2),
            Phase::Reveal { .. } => Some(REVEAL_SECS),
            Phase::Scores => Some(SCORES_SECS),
            Phase::FinalReveal => Some(FINAL_REVEAL_SECS),
        }
    }

    fn enter(&mut self, phase: Phase, now: u64) {
        self.phase = phase;
        self.paused = None;
        self.deadline = self.secs(phase).map(|s| now + s * 1000);
    }

    /// Run timers and move on once everyone's done. Returns whether anything
    /// changed. Called every fraction of a second, and after each action.
    pub fn tick(&mut self, now: u64) -> bool {
        let mut changed = false;
        // A few steps at most (e.g. a matchup with nothing to vote on goes
        // straight to its reveal); the cap is just a guard.
        for _ in 0..4 {
            if self.paused.is_some() {
                break;
            }
            let timed_out = self.deadline.is_some_and(|d| now >= d);
            if !(timed_out || self.everyone_done()) {
                break;
            }
            self.advance(now);
            changed = true;
        }
        changed
    }

    /// Whether the current phase can end early because nobody's left to act.
    fn everyone_done(&self) -> bool {
        match self.phase {
            Phase::Answer => self
                .matchups
                .iter()
                .all(|m| m.answers.iter().all(Option::is_some)),
            Phase::FinalAnswer => self.last.as_ref().unwrap().answers.iter().all(Option::is_some),
            // Votes: wait only for voters whose phones are connected.
            Phase::Vote { idx } => {
                let m = &self.matchups[idx];
                (0..self.players.len())
                    .filter(|&p| m.side_of(p).is_none() && self.connected(p))
                    .all(|p| m.voted(p).is_some())
            }
            Phase::FinalVote => {
                let f = self.last.as_ref().unwrap();
                (0..self.players.len())
                    .filter(|&p| f.choices(p) > 0 && self.connected(p))
                    .all(|p| f.votes[p].len() >= FINAL_VOTES)
            }
            _ => false,
        }
    }

    fn advance(&mut self, now: u64) {
        match self.phase {
            Phase::Lobby | Phase::GameOver => {}
            Phase::Answer => {
                self.fill_safety_answers();
                self.goto_matchup(0, now);
            }
            Phase::Vote { idx } => {
                self.score_matchup(idx);
                self.enter(Phase::Reveal { idx }, now);
            }
            Phase::Reveal { idx } => self.goto_matchup(idx + 1, now),
            Phase::Scores => {
                if self.round < self.settings.rounds {
                    self.start_round(self.round + 1, now);
                } else if self.settings.final_round {
                    self.start_final(now);
                } else {
                    self.enter(Phase::GameOver, now);
                }
            }
            Phase::FinalAnswer => {
                self.fill_safety_answers();
                let f = self.last.as_mut().unwrap();
                let mut order: Vec<usize> =
                    (0..f.answers.len()).filter(|&p| f.answers[p].is_some()).collect();
                order.shuffle(&mut rand::rng());
                f.order = order;
                // With fewer than two answers there's nothing to choose between.
                if f.order.len() >= 2 {
                    self.enter(Phase::FinalVote, now);
                } else {
                    self.score_final();
                    self.enter(Phase::FinalReveal, now);
                }
            }
            Phase::FinalVote => {
                self.score_final();
                self.enter(Phase::FinalReveal, now);
            }
            Phase::FinalReveal => self.enter(Phase::GameOver, now),
        }
    }

    /// When answering ends, anyone who didn't answer gets a safety answer.
    /// Each one is different, so two safety answers can't jinx each other.
    fn fill_safety_answers(&mut self) {
        let mut bank: Vec<&str> = prompts::SAFETY.to_vec();
        bank.shuffle(&mut rand::rng());
        let mut next = move || bank.pop().unwrap_or("Something hilarious").to_string();
        for m in &mut self.matchups {
            for s in 0..2 {
                if m.answers[s].is_none() {
                    m.answers[s] = Some(next());
                    m.safety[s] = true;
                }
            }
        }
        if let Some(f) = &mut self.last {
            f.safety.resize(f.answers.len(), false);
            for p in 0..f.answers.len() {
                if f.answers[p].is_none() {
                    f.answers[p] = Some(next());
                    f.safety[p] = true;
                }
            }
        }
    }

    fn goto_matchup(&mut self, idx: usize, now: u64) {
        if idx >= self.matchups.len() {
            self.enter(Phase::Scores, now);
        } else if self.matchups[idx].needs_vote() {
            self.enter(Phase::Vote { idx }, now);
        } else {
            self.score_matchup(idx);
            self.enter(Phase::Reveal { idx }, now);
        }
    }

    /// Draw `n` unused prompts from `bank`, starting the bank over if it runs out.
    fn draw(&mut self, bank: &[&str], n: usize) -> Vec<String> {
        let mut rng = rand::rng();
        let mut fresh: Vec<&str> = bank.iter().copied().filter(|p| !self.used.contains(*p)).collect();
        if fresh.len() < n {
            for p in bank {
                self.used.remove(*p);
            }
            fresh = bank.to_vec();
        }
        fresh.shuffle(&mut rng);
        let picked: Vec<String> = fresh.into_iter().take(n).map(String::from).collect();
        self.used.extend(picked.iter().cloned());
        picked
    }

    /// Put a random player's name (not one of `skip`) in place of `{player}`.
    fn fill_name(&self, prompt: &str, skip: &[usize]) -> String {
        if !prompt.contains("{player}") {
            return prompt.to_string();
        }
        let others: Vec<usize> = (0..self.players.len()).filter(|p| !skip.contains(p)).collect();
        let pick = others.choose(&mut rand::rng()).copied().unwrap_or(0);
        prompt.replace("{player}", &self.players[pick].name)
    }

    /// Pair everyone up: seat players around a random circle, and each
    /// prompt goes to two neighbors. That gives everyone exactly two prompts,
    /// each against a different opponent.
    fn start_round(&mut self, round: u8, now: u64) {
        let n = self.players.len();
        let mut rng = rand::rng();
        let before: HashSet<(usize, usize)> = self
            .matchups
            .iter()
            .map(|m| (m.authors[0].min(m.authors[1]), m.authors[0].max(m.authors[1])))
            .collect();
        let pairs_of = |order: &[usize]| -> Vec<(usize, usize)> {
            (0..n).map(|i| (order[i], order[(i + 1) % n])).collect()
        };
        // Try a few circles; keep the one that repeats the fewest last-round pairs.
        let mut best: Option<(usize, Vec<(usize, usize)>)> = None;
        for _ in 0..60 {
            let mut order: Vec<usize> = (0..n).collect();
            order.shuffle(&mut rng);
            let pairs = pairs_of(&order);
            let repeats = pairs
                .iter()
                .filter(|(a, b)| before.contains(&(*a.min(b), *a.max(b))))
                .count();
            if best.as_ref().is_none_or(|(r, _)| repeats < *r) {
                best = Some((repeats, pairs));
            }
            if repeats == 0 {
                break;
            }
        }
        let mut pairs = best.unwrap().1;

        // Voting order: avoid the same player in back-to-back matchups.
        let mut best_order: Option<(usize, Vec<(usize, usize)>)> = None;
        for _ in 0..60 {
            pairs.shuffle(&mut rng);
            let clashes = pairs
                .windows(2)
                .filter(|w| w[0].0 == w[1].0 || w[0].0 == w[1].1 || w[0].1 == w[1].0 || w[0].1 == w[1].1)
                .count();
            if best_order.as_ref().is_none_or(|(c, _)| clashes < *c) {
                best_order = Some((clashes, pairs.clone()));
            }
            if clashes == 0 {
                break;
            }
        }
        let pairs = best_order.unwrap().1;

        let prompts = self.draw(prompts::ROUND, n);
        self.matchups = pairs
            .into_iter()
            .zip(prompts)
            .map(|((a, b), prompt)| {
                // A prompt about a player is never about the two answering it.
                let prompt = self.fill_name(&prompt, &[a, b]);
                // Random sides, so side A isn't always the same seat.
                if rand::random::<bool>() { Matchup::new(prompt, a, b) } else { Matchup::new(prompt, b, a) }
            })
            .collect();
        self.round = round;
        self.round_start = self.players.iter().map(|p| p.score).collect();
        self.enter(Phase::Answer, now);
    }

    fn start_final(&mut self, now: u64) {
        let n = self.players.len();
        let prompt = self.draw(prompts::FINAL, 1).remove(0);
        let prompt = self.fill_name(&prompt, &[]);
        self.last = Some(Final {
            prompt,
            answers: vec![None; n],
            safety: vec![false; n],
            votes: vec![vec![]; n],
            order: vec![],
            points: vec![0; n],
            winners: vec![],
            sweep: None,
        });
        self.round = self.settings.rounds + 1;
        self.round_start = self.players.iter().map(|p| p.score).collect();
        self.enter(Phase::FinalAnswer, now);
    }

    fn score_matchup(&mut self, idx: usize) {
        let mult = if self.settings.double_points { 1 << (self.round.max(1) - 1) } else { 1 };
        let m = &mut self.matchups[idx];
        if m.outcome.is_some() {
            return;
        }
        let outcome = match (&m.answers[0], &m.answers[1]) {
            (None, None) => Outcome::NoAnswers,
            (Some(_), None) => Outcome::Forfeit { side: 0 },
            (None, Some(_)) => Outcome::Forfeit { side: 1 },
            (Some(a), Some(b)) if jinx(a, b) => Outcome::Jinx,
            _ => {
                let v = [m.votes[0].len(), m.votes[1].len()];
                let total = v[0] + v[1];
                if total > 0 {
                    for s in 0..2 {
                        m.points[s] = share(POT * mult, v[s], total);
                    }
                }
                if v[0] == v[1] {
                    Outcome::Tie
                } else {
                    let side = if v[0] > v[1] { 0 } else { 1 };
                    let sweep = v[1 - side] == 0;
                    m.points[side] += WIN_BONUS * mult;
                    if sweep {
                        m.points[side] += SWEEP_BONUS * mult;
                    }
                    Outcome::Win { side, sweep }
                }
            }
        };
        if let Outcome::Forfeit { side } = outcome {
            m.points[side] = FORFEIT_POINTS * mult;
        }
        for s in 0..2 {
            if m.safety[s] {
                m.points[s] /= SAFETY_DIVISOR;
            }
        }
        m.outcome = Some(outcome);
        let (authors, points) = (m.authors, m.points);
        for s in 0..2 {
            self.players[authors[s]].score += points[s];
        }
    }

    fn score_final(&mut self) {
        let f = self.last.as_mut().unwrap();
        let n = f.answers.len();
        let tally = f.tally();
        let total: usize = tally.iter().sum();
        let voters = f.votes.iter().filter(|v| !v.is_empty()).count();
        if f.order.len() == 1 {
            // The only answer wins by default, as if it got one person's votes.
            let p = f.order[0];
            f.points[p] = FINAL_VOTE_POINTS * FINAL_VOTES as u32;
            f.winners = vec![p];
        } else if total > 0 {
            let top = *tally.iter().max().unwrap();
            for p in 0..n {
                f.points[p] = tally[p] as u32 * FINAL_VOTE_POINTS;
            }
            f.winners = (0..n).filter(|&p| tally[p] == top).collect();
            if f.winners.len() == 1 {
                let w = f.winners[0];
                f.points[w] += FINAL_WIN_BONUS;
                if top == total && voters >= 2 {
                    f.sweep = Some(w);
                    f.points[w] += FINAL_SWEEP_BONUS;
                }
            }
        }
        for p in 0..n {
            if f.safety.get(p).copied().unwrap_or(false) {
                f.points[p] /= SAFETY_DIVISOR;
            }
        }
        let points = f.points.clone();
        for (p, pts) in points.into_iter().enumerate() {
            self.players[p].score += pts;
        }
    }

    // ------------------------------------------------------------- view

    /// Whether player `p` still has something to do in this phase:
    /// "todo", "done", or "none" (nothing to do, e.g. an author during a vote).
    fn status(&self, p: usize) -> &'static str {
        let s = |done: bool| if done { "done" } else { "todo" };
        match self.phase {
            Phase::Answer => s(self
                .matchups
                .iter()
                .all(|m| m.side_of(p).is_none_or(|side| m.answers[side].is_some()))),
            Phase::Vote { idx } => {
                let m = &self.matchups[idx];
                if m.side_of(p).is_some() { "none" } else { s(m.voted(p).is_some()) }
            }
            Phase::FinalAnswer => s(self.last.as_ref().unwrap().answers[p].is_some()),
            Phase::FinalVote => {
                let f = self.last.as_ref().unwrap();
                if f.choices(p) == 0 { "none" } else { s(f.votes[p].len() >= FINAL_VOTES) }
            }
            _ => "none",
        }
    }

    fn matchup_view(&self, idx: usize, reveal: bool) -> Value {
        let m = &self.matchups[idx];
        let mut v = json!({
            "prompt": m.prompt,
            "answers": m.answers,
        });
        if reveal {
            v["authors"] = json!(m.authors);
            v["votes"] = json!(m.votes);
            v["points"] = json!(m.points);
            v["outcome"] = json!(m.outcome);
            v["safety"] = json!(m.safety);
        }
        v
    }

    fn final_view(&self) -> Value {
        let Some(f) = &self.last else { return Value::Null };
        let mut v = json!({ "prompt": f.prompt });
        match self.phase {
            Phase::FinalVote => {
                v["answers"] = json!(f.order.iter().map(|&a| &f.answers[a]).collect::<Vec<_>>());
            }
            Phase::FinalReveal | Phase::GameOver => {
                let tally = f.tally();
                // Most votes first.
                let mut order = f.order.clone();
                order.sort_by_key(|&a| std::cmp::Reverse(tally[a]));
                v["results"] = json!(order.iter().map(|&a| json!({
                    "author": a,
                    "text": f.answers[a],
                    "votes": tally[a],
                    // [voter, how many of their votes] pairs.
                    "voters": (0..f.votes.len())
                        .map(|p| (p, f.votes[p].iter().filter(|&&x| x == a).count()))
                        .filter(|&(_, k)| k > 0)
                        .collect::<Vec<_>>(),
                    "points": f.points[a],
                    "safety": f.safety.get(a).copied().unwrap_or(false),
                })).collect::<Vec<_>>());
                v["winners"] = json!(f.winners);
                v["sweep"] = json!(f.sweep);
            }
            _ => {}
        }
        v
    }

    /// The JSON a screen gets: everything public, plus your own prompts and
    /// votes if `token` is a player's.
    pub fn view(&self, token: Option<&str>, now: u64) -> Value {
        let me = token.and_then(|t| self.players.iter().position(|p| p.token == t));
        let players: Vec<Value> = self
            .players
            .iter()
            .enumerate()
            .map(|(i, p)| {
                json!({
                    "name": p.name,
                    "color": p.color,
                    "score": p.score,
                    "gained": p.score - self.round_start.get(i).copied().unwrap_or(p.score).min(p.score),
                    "connected": self.connected(i),
                    "status": self.status(i),
                })
            })
            .collect();
        let (matchup, matchup_index) = match self.phase {
            Phase::Vote { idx } => (self.matchup_view(idx, false), Some(idx)),
            Phase::Reveal { idx } => (self.matchup_view(idx, true), Some(idx)),
            _ => (Value::Null, None),
        };
        let mut v = json!({
            "type": "state",
            "phase": self.phase,
            "round": self.round,
            "settings": self.settings,
            "max_rounds": MAX_ROUNDS,
            "min_answer_secs": MIN_ANSWER_SECS,
            "max_answer_secs": MAX_ANSWER_SECS,
            "in_final": self.last.is_some(),
            "time_left": self.deadline.map(|d| d.saturating_sub(now)),
            // The whole phase's length, for drawing how much of it is left.
            "time_total": self.secs(self.phase).map(|s| s * 1000),
            "paused": self.paused.is_some(),
            "paused_left": self.paused,
            "players": players,
            "colors": COLORS,
            "min_players": MIN_PLAYERS,
            "max_players": MAX_PLAYERS,
            "max_answer": MAX_ANSWER,
            "final_votes": FINAL_VOTES,
            "matchup": matchup,
            "matchup_index": matchup_index,
            "matchup_count": self.matchups.len(),
            "final": self.final_view(),
            "me": Value::Null,
        });
        if let Some(p) = me {
            let prompts: Vec<Value> = if self.phase == Phase::Answer {
                self.matchups
                    .iter()
                    .enumerate()
                    .filter_map(|(i, m)| {
                        m.side_of(p).map(|s| json!({ "idx": i, "prompt": m.prompt, "answer": m.answers[s] }))
                    })
                    .collect()
            } else {
                vec![]
            };
            let (my_side, my_vote) = match self.phase {
                Phase::Vote { idx } | Phase::Reveal { idx } => {
                    let m = &self.matchups[idx];
                    (m.side_of(p), m.voted(p))
                }
                _ => (None, None),
            };
            let (final_answer, final_slot, final_vote) = match &self.last {
                Some(f) => (
                    f.answers[p].clone(),
                    f.order.iter().position(|&a| a == p),
                    // Votes given to each slot.
                    f.order.iter().map(|&a| f.votes[p].iter().filter(|&&x| x == a).count()).collect::<Vec<_>>(),
                ),
                _ => (None, None, vec![]),
            };
            let mut ranked: Vec<u32> = self.players.iter().map(|x| x.score).collect();
            ranked.sort_unstable_by(|a, b| b.cmp(a));
            let rank = ranked.iter().position(|&s| s == self.players[p].score).unwrap() + 1;
            v["me"] = json!({
                "index": p,
                "host": p == 0,
                "rank": rank,
                "prompts": prompts,
                "side": my_side,
                "vote": my_vote,
                "final_answer": final_answer,
                "final_slot": final_slot,
                "final_votes": final_vote,
            });
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng;

    fn game(n: usize) -> Game {
        let mut g = Game::new();
        for i in 0..n {
            let t = format!("t{i}");
            g.set_online(&t, 1);
            g.apply(Some(&t), Action::Join { name: format!("P{i}"), color: None }, 0).unwrap();
        }
        g
    }

    fn tok(p: usize) -> String {
        format!("t{p}")
    }

    /// Bots answer (sometimes not), vote at random and play to the end.
    fn play(n: usize, rng: &mut impl Rng) -> Game {
        let mut g = game(n);
        let mut now = 1_000;
        let set = Action::SetSettings {
            rounds: Some(rng.random_range(1..=MAX_ROUNDS)),
            final_round: Some(rng.random_bool(0.7)),
            answer_secs: Some(if rng.random_bool(0.2) { 0 } else { rng.random_range(3..=18) * 10 }),
            double_points: Some(rng.random_bool(0.5)),
        };
        g.apply(None, set, now).unwrap();
        let timed = g.settings.answer_secs > 0;
        g.apply(None, Action::Start, now).unwrap();
        let mut rounds_seen = HashSet::new();
        for _ in 0..10_000 {
            match g.phase {
                Phase::GameOver => break,
                Phase::Answer => {
                    rounds_seen.insert(g.round);
                    // Each player has exactly two prompts, against different people.
                    for p in 0..n {
                        let mine: Vec<&Matchup> =
                            g.matchups.iter().filter(|m| m.side_of(p).is_some()).collect();
                        assert_eq!(mine.len(), 2);
                        assert_ne!(mine[0].authors, mine[1].authors);
                    }
                    for i in 0..g.matchups.len() {
                        for p in g.matchups[i].authors {
                            if rng.random_bool(0.9) {
                                let text = if rng.random_bool(0.1) { "same".into() } else { format!("a{}", rng.random::<u32>()) };
                                let _ = g.apply(Some(&tok(p)), Action::Answer { idx: i, text }, now);
                            }
                        }
                    }
                }
                Phase::Vote { idx } => {
                    let m = g.matchups[idx].clone();
                    for p in 0..n {
                        let r = g.apply(Some(&tok(p)), Action::Vote { side: rng.random_range(0..2) }, now);
                        assert_eq!(r.is_ok(), m.side_of(p).is_none());
                        if !matches!(g.phase, Phase::Vote { .. }) {
                            break;
                        }
                    }
                }
                Phase::FinalAnswer => {
                    for p in 0..n {
                        if rng.random_bool(0.9) {
                            let _ = g.apply(Some(&tok(p)), Action::FinalAnswer { text: format!("f{p}") }, now);
                        }
                    }
                }
                Phase::FinalVote => {
                    let len = g.last.as_ref().unwrap().order.len();
                    for p in 0..n {
                        for _ in 0..4 {
                            let slot = rng.random_range(0..len);
                            let _ = g.apply(Some(&tok(p)), Action::FinalVote { slot }, now);
                            if rng.random_bool(0.2) {
                                let _ = g.apply(Some(&tok(p)), Action::FinalUnvote { slot }, now);
                            }
                        }
                        if g.phase != Phase::FinalVote {
                            break;
                        }
                        assert!(g.last.as_ref().unwrap().votes[p].len() <= FINAL_VOTES);
                    }
                }
                _ => {}
            }
            // Let timers run out for anything left; with no timers the host moves on.
            now += 500;
            if !g.tick(now) && !timed && rng.random_bool(0.2) && g.phase != Phase::GameOver {
                g.apply(None, Action::Next, now).unwrap();
            }
            let _ = g.view(Some("t0"), now);
            let _ = g.view(None, now);
        }
        assert_eq!(g.phase, Phase::GameOver);
        assert_eq!(rounds_seen.len(), g.settings.rounds as usize);
        assert_eq!(g.last.is_some(), g.settings.final_round);
        g
    }

    #[test]
    fn full_games() {
        let mut rng = rand::rng();
        for n in MIN_PLAYERS..=MAX_PLAYERS {
            for _ in 0..8 {
                let g = play(n, &mut rng);
                // Scores add up to what every matchup and the final handed out.
                let total: u32 = g.players.iter().map(|p| p.score).sum();
                let final_pts: u32 = g.last.as_ref().map_or(0, |f| f.points.iter().sum());
                assert!(total >= final_pts);
                // And the save file round-trips.
                let json = serde_json::to_string(&g).unwrap();
                let back: Game = serde_json::from_str(&json).unwrap();
                assert_eq!(back.players.len(), n);
            }
        }
    }

    #[test]
    fn sweep_and_bonus() {
        let mut g = game(4);
        g.apply(None, Action::Start, 0).unwrap();
        for i in 0..4 {
            for p in g.matchups[i].authors {
                g.apply(Some(&tok(p)), Action::Answer { idx: i, text: format!("{p}-{i}") }, 0).unwrap();
            }
        }
        assert_eq!(g.phase, Phase::Vote { idx: 0 });
        let m = g.matchups[0].clone();
        let before = g.players[m.authors[0]].score;
        for p in 0..4 {
            if m.side_of(p).is_none() {
                g.apply(Some(&tok(p)), Action::Vote { side: 0 }, 0).unwrap();
            }
        }
        assert_eq!(g.phase, Phase::Reveal { idx: 0 });
        assert_eq!(g.matchups[0].outcome, Some(Outcome::Win { side: 0, sweep: true }));
        assert_eq!(g.players[m.authors[0]].score - before, POT + WIN_BONUS + SWEEP_BONUS);
    }

    #[test]
    fn jinx_and_safety_answers() {
        let mut g = game(3);
        g.apply(None, Action::Start, 0).unwrap();
        let [a, b] = g.matchups[0].authors;
        g.apply(Some(&tok(a)), Action::Answer { idx: 0, text: "Hot Dog!".into() }, 0).unwrap();
        g.apply(Some(&tok(b)), Action::Answer { idx: 0, text: "hot dog".into() }, 0).unwrap();
        let [c, d] = g.matchups[1].authors;
        g.apply(Some(&tok(c)), Action::Answer { idx: 1, text: "only me".into() }, 0).unwrap();
        g.tick(80_000 + 1); // time runs out
        assert_eq!(g.phase, Phase::Reveal { idx: 0 });
        assert_eq!(g.matchups[0].outcome, Some(Outcome::Jinx));
        assert_eq!(g.matchups[0].points, [0, 0]);
        // Everyone who didn't answer got a safety answer, all different.
        let m1 = &g.matchups[1];
        assert_eq!(m1.safety, [false, true]);
        assert!(prompts::SAFETY.contains(&m1.answers[1].as_deref().unwrap()));
        assert_eq!(g.matchups[2].safety, [true, true]);
        assert_ne!(g.matchups[2].answers[0], g.matchups[2].answers[1]);
        // Matchup 1 gets voted on; the safety answer sweeps but earns half.
        g.apply(None, Action::Next, 80_002).unwrap();
        assert_eq!(g.phase, Phase::Vote { idx: 1 });
        let voter = (0..3).find(|p| ![c, d].contains(p)).unwrap();
        let before = g.players[d].score;
        g.apply(Some(&tok(voter)), Action::Vote { side: 1 }, 80_003).unwrap();
        assert_eq!(g.phase, Phase::Reveal { idx: 1 });
        assert_eq!(g.players[d].score - before, (POT + WIN_BONUS + SWEEP_BONUS) / 2);
        assert_eq!(g.matchups[1].points[0], 0);
    }

    #[test]
    fn answers_stay_secret() {
        let mut g = game(3);
        g.apply(None, Action::Start, 0).unwrap();
        let [a, _] = g.matchups[0].authors;
        g.apply(Some(&tok(a)), Action::Answer { idx: 0, text: "secret words".into() }, 0).unwrap();
        let other = (0..3).find(|&p| g.matchups[0].side_of(p).is_none()).unwrap();
        assert!(!g.view(None, 0).to_string().contains("secret words"));
        assert!(!g.view(Some(&tok(other)), 0).to_string().contains("secret words"));
        assert!(g.view(Some(&tok(a)), 0).to_string().contains("secret words"));
    }

    #[test]
    fn player_prompts_name_someone_else() {
        let mut g = game(3);
        g.apply(None, Action::Start, 0).unwrap();
        for _ in 0..200 {
            g.matchups = vec![];
            g.used.clear();
            // Only {player} prompts left to draw.
            for p in prompts::ROUND.iter().filter(|p| !p.contains("{player}")) {
                g.used.insert(p.to_string());
            }
            g.start_round(1, 0);
            for m in &g.matchups {
                assert!(!m.prompt.contains('{'), "{}", m.prompt);
                // With 3 players, the name must be the one player not answering.
                let other = (0..3).find(|p| !m.authors.contains(p)).unwrap();
                assert!(m.prompt.contains(&g.players[other].name), "{}", m.prompt);
            }
        }
    }

    #[test]
    fn final_votes_stack() {
        let mut g = game(4);
        let set = Action::SetSettings { rounds: Some(1), final_round: Some(true), answer_secs: None, double_points: None };
        g.apply(None, set, 0).unwrap();
        g.apply(None, Action::Start, 0).unwrap();
        while g.phase != Phase::FinalAnswer {
            g.apply(None, Action::Next, 0).unwrap();
        }
        for p in 0..4 {
            g.apply(Some(&tok(p)), Action::FinalAnswer { text: format!("answer {p}") }, 0).unwrap();
        }
        assert_eq!(g.phase, Phase::FinalVote);
        let order = g.last.as_ref().unwrap().order.clone();
        let slot_of = |a: usize| order.iter().position(|&x| x == a).unwrap();
        let before = g.players[0].score;
        // Players 1 and 2 put all three votes on player 0; player 3 splits.
        for p in [1, 2] {
            for _ in 0..3 {
                g.apply(Some(&tok(p)), Action::FinalVote { slot: slot_of(0) }, 0).unwrap();
            }
            assert!(g.apply(Some(&tok(p)), Action::FinalVote { slot: slot_of(0) }, 0).is_err());
        }
        assert!(g.apply(Some(&tok(3)), Action::FinalVote { slot: slot_of(3) }, 0).is_err());
        g.apply(Some(&tok(3)), Action::FinalVote { slot: slot_of(1) }, 0).unwrap();
        g.apply(Some(&tok(3)), Action::FinalUnvote { slot: slot_of(1) }, 0).unwrap();
        assert!(g.apply(Some(&tok(3)), Action::FinalUnvote { slot: slot_of(1) }, 0).is_err());
        g.apply(Some(&tok(3)), Action::FinalVote { slot: slot_of(0) }, 0).unwrap();
        g.apply(Some(&tok(3)), Action::FinalVote { slot: slot_of(1) }, 0).unwrap();
        g.apply(Some(&tok(3)), Action::FinalVote { slot: slot_of(2) }, 0).unwrap();
        assert_eq!(g.phase, Phase::FinalVote); // player 0 hasn't voted yet
        for s in [slot_of(1), slot_of(1), slot_of(2)] {
            g.apply(Some(&tok(0)), Action::FinalVote { slot: s }, 0).unwrap();
        }
        assert_eq!(g.phase, Phase::FinalReveal);
        // 7 of 12 votes, the most, but not all of them.
        assert_eq!(g.players[0].score - before, 7 * FINAL_VOTE_POINTS + FINAL_WIN_BONUS);
        assert_eq!(g.last.as_ref().unwrap().sweep, None);
    }

    #[test]
    fn old_final_votes_load() {
        let v: Vec<Vec<usize>> = ballots(json!([null, 2, [1, 1, 0]])).unwrap();
        assert_eq!(v, vec![vec![], vec![2], vec![1, 1, 0]]);
    }

    #[test]
    fn rename_any_time() {
        let mut g = game(3);
        g.apply(None, Action::Start, 0).unwrap();
        g.apply(Some(&tok(1)), Action::Rename { name: "  New   Name  ".into() }, 0).unwrap();
        assert_eq!(g.players[1].name, "New Name");
        // Names stay unique (ignoring case), but keeping your own is fine.
        assert!(g.apply(Some(&tok(2)), Action::Rename { name: "new name".into() }, 0).is_err());
        g.apply(Some(&tok(1)), Action::Rename { name: "NEW NAME".into() }, 0).unwrap();
        assert!(g.apply(Some(&tok(1)), Action::Rename { name: "   ".into() }, 0).is_err());
        assert!(g.apply(None, Action::Rename { name: "TV".into() }, 0).is_err());
    }

    #[test]
    fn settings() {
        let mut g = game(3);
        let set = |r, f, s| Action::SetSettings { rounds: r, final_round: f, answer_secs: s, double_points: None };
        assert!(g.apply(None, set(Some(0), None, None), 0).is_err());
        assert!(g.apply(None, set(Some(MAX_ROUNDS + 1), None, None), 0).is_err());
        assert!(g.apply(None, set(None, None, Some(10)), 0).is_err());
        // Only the host (TV or first player) can change them.
        assert!(g.apply(Some(&tok(1)), set(Some(3), None, None), 0).is_err());
        g.apply(Some(&tok(0)), set(Some(1), Some(false), Some(60)), 0).unwrap();
        assert_eq!(g.settings, Settings { rounds: 1, final_round: false, answer_secs: 60, double_points: false });
        g.apply(None, Action::Start, 0).unwrap();
        assert!(g.apply(None, set(Some(3), None, None), 0).is_err());
        // 60s to answer, then a quarter of that (15s) to vote.
        assert!(!g.tick(59_999));
        let only_answer = g.matchups[0].authors[0];
        g.apply(Some(&tok(only_answer)), Action::Answer { idx: 0, text: "x".into() }, 59_999).unwrap();
        g.tick(60_000);
        // The other side got a safety answer, so matchup 0 is voted on.
        assert_eq!(g.phase, Phase::Vote { idx: 0 });
        // One round and no final: straight from the scores to the end.
        while g.phase != Phase::Scores {
            g.apply(None, Action::Next, 60_000).unwrap();
        }
        g.apply(None, Action::Next, 60_000).unwrap();
        assert_eq!(g.phase, Phase::GameOver);
    }

    /// With the setting on, points double every round: round 3 is worth 4×.
    #[test]
    fn double_points_setting() {
        for double in [false, true] {
            let mut g = game(3);
            let set = Action::SetSettings { rounds: Some(3), final_round: None, answer_secs: None, double_points: Some(double) };
            g.apply(None, set, 0).unwrap();
            g.apply(None, Action::Start, 0).unwrap();
            while g.round < 3 {
                g.apply(None, Action::Next, 0).unwrap();
            }
            // Matchup 0's only voter picks side 0: a sweep.
            let [a, b] = g.matchups[0].authors;
            g.apply(Some(&tok(a)), Action::Answer { idx: 0, text: "x".into() }, 0).unwrap();
            g.apply(Some(&tok(b)), Action::Answer { idx: 0, text: "y".into() }, 0).unwrap();
            g.apply(None, Action::Next, 0).unwrap();
            let voter = (0..3).find(|p| ![a, b].contains(p)).unwrap();
            g.apply(Some(&tok(voter)), Action::Vote { side: 0 }, 0).unwrap();
            let full = POT + WIN_BONUS + SWEEP_BONUS;
            assert_eq!(g.matchups[0].points[0], if double { 4 * full } else { full });
        }
    }

    #[test]
    fn old_saves_load() {
        // Saves from before the settings existed had a "timers" field instead.
        let mut v = serde_json::to_value(game(3)).unwrap();
        v.as_object_mut().unwrap().remove("settings");
        v["timers"] = json!("normal");
        let g: Game = serde_json::from_value(v).unwrap();
        assert_eq!(g.settings, Settings::default());
    }

    #[test]
    fn pause_holds_the_timer() {
        let mut g = game(3);
        g.apply(None, Action::Start, 0).unwrap();
        g.apply(None, Action::Pause, 10_000).unwrap();
        assert!(!g.tick(10_000_000));
        assert_eq!(g.phase, Phase::Answer);
        g.apply(None, Action::Resume, 10_000_000).unwrap();
        assert!(!g.tick(10_000_000 + 69_000));
        assert!(g.tick(10_000_000 + 70_001));
    }
}
