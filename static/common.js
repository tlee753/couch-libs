// Shared by the TV view and the player view.

// Theme: dark by default, remembered per device. The <head> of each page applies it before paint.
function themeIcon() {
  return document.documentElement.dataset.theme === 'light' ? '🌙' : '☀️';
}
function toggleTheme() {
  const t = document.documentElement.dataset.theme === 'light' ? 'dark' : 'light';
  document.documentElement.dataset.theme = t;
  localStorage.setItem('couchlibs-theme', t);
}

function connect(token, onState, onError) {
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  const url = `${proto}://${location.host}/ws` + (token ? `?token=${encodeURIComponent(token)}` : '');
  let ws;
  const open = () => {
    ws = new WebSocket(url);
    ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.type === 'state') {
        // Server says how long is left; count down from our own clock.
        m.endsAt = m.time_left == null ? null : performance.now() + m.time_left;
        onState(m);
      } else if (m.type === 'error') onError(m.message);
    };
    ws.onclose = () => setTimeout(open, 1000);
  };
  open();
  return {
    send(msg) {
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
      else onError('Reconnecting… try again in a second');
    },
  };
}

function esc(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

/** Whole seconds left on the timer, or null when there's no timer. */
function secondsLeft(st) {
  if (st.paused) return Math.ceil(st.paused_left / 1000);
  if (st.endsAt == null) return null;
  return Math.max(0, Math.ceil((st.endsAt - performance.now()) / 1000));
}

// ------------------------------------------------------------- clock

/** Countdown clock: a ring that drains as time runs out, with the seconds in the middle. */
const CLOCK_HTML = `<svg viewBox="0 0 100 100" aria-hidden="true"><circle class="track" cx="50" cy="50" r="45"/><circle class="ring" cx="50" cy="50" r="45"/></svg>
  <span class="timer"></span><span class="paused" hidden>PAUSED</span>`;
const RING = 2 * Math.PI * 45; // the ring's circumference in SVG units

/** Update a .clock element; it shows only while players are answering or voting. */
function renderClock(el, st) {
  if (!el.firstChild) el.innerHTML = CLOCK_HTML;
  const s = secondsLeft(st);
  const counting = ['answer', 'vote', 'final_answer', 'final_vote'].includes(st.phase.kind);
  const show = s != null && counting;
  el.hidden = !show;
  if (!show) return;
  const ms = st.paused ? st.paused_left : Math.max(0, st.endsAt - performance.now());
  const frac = st.time_total ? Math.min(1, ms / st.time_total) : 1;
  const ring = el.querySelector('.ring');
  el.querySelector('.timer').textContent = s;
  ring.style.strokeDasharray = RING;
  ring.style.strokeDashoffset = RING * (1 - frac);
  el.querySelector('.paused').hidden = !st.paused;
  // Green for the first half, yellow after that, red for the last 10 seconds.
  const low = s <= 10 && !st.paused;
  el.classList.toggle('low', low);
  el.classList.toggle('fresh', !low && !st.paused && frac > 0.5);
  el.classList.toggle('is-paused', !!st.paused);
}

/** Replace an element's HTML only when it changed, so typing and focus survive updates. */
function setHtml(el, html) {
  if (el._html !== html) {
    el._html = html;
    el.innerHTML = html;
  }
}

function avatar(p, size = '') {
  const initial = esc([...p.name][0] || '?').toUpperCase();
  return `<span class="avatar ${size}" style="--c:${p.color}">${initial}</span>`;
}

function chip(p) {
  return `<span class="chip">${avatar(p, 'sm')}${esc(p.name)}</span>`;
}

function fmt(n) {
  return n.toLocaleString('en-US');
}

function plural(n, word) {
  return `${n} ${word}${n === 1 ? '' : 's'}`;
}

/** Banner text for a revealed matchup. */
function outcomeText(st, m) {
  const o = m.outcome;
  if (!o) return '';
  const name = (side) => esc(st.players[m.authors[side]].name);
  switch (o.kind) {
    case 'win': return o.sweep ? `🧹 CLEAN SWEEP for ${name(o.side)}!` : `${name(o.side)} takes it!`;
    case 'tie': return 'Dead even!';
    case 'jinx': return '🤝 JINX! Same answer, no points';
    case 'forfeit': return `${name(1 - o.side)} didn't answer`;
    case 'no_answers': return 'Nobody answered this one 🦗';
  }
  return '';
}

function roundName(st) {
  if (st.in_final) return 'Final round';
  return st.round ? `Round ${st.round} of ${st.settings.rounds}` : '';
}

/** Points multiplier for a regular round: doubles every round when that setting is on. */
function roundMult(round) {
  return 2 ** (round - 1);
}

/** What comes after the scores screen. */
function nextText(st) {
  if (st.round < st.settings.rounds) return `Round ${st.round + 1} is next${st.settings.double_points ? `, worth ${roundMult(st.round + 1)}× points` : ''}!`;
  return st.settings.final_round ? 'The final round is next!' : 'That was the last round!';
}

// ------------------------------------------------------------ settings

/** Lobby settings: rounds, final round on/off, answer time. Host only. */
function settingsHtml(st) {
  const s = st.settings;
  const off = s.answer_secs === 0;
  const secs = off ? (settingsHtml.last || 80) : s.answer_secs;
  return `<div class="settings">
    <div class="set"><span class="lbl">Rounds</span>
      <div class="stepper"><button class="secondary" data-act="rounds" data-d="-1" ${s.rounds <= 1 ? 'disabled' : ''} aria-label="Fewer rounds">−</button>
      <b>${s.rounds}</b><button class="secondary" data-act="rounds" data-d="1" ${s.rounds >= st.max_rounds ? 'disabled' : ''} aria-label="More rounds">+</button></div></div>
    <div class="set"><span class="lbl">Final round</span>
      <button class="toggle ${s.final_round ? 'on' : ''}" data-act="final" role="switch" aria-checked="${s.final_round}"><span></span></button></div>
    <div class="set"><span class="lbl">Double points each round</span>
      <button class="toggle ${s.double_points ? 'on' : ''}" data-act="double" role="switch" aria-checked="${s.double_points}"><span></span></button></div>
    <div class="set timer-set"><span class="lbl">Answer time</span>
      <input type="range" id="secs" min="${st.min_answer_secs}" max="${st.max_answer_secs}" step="10" value="${secs}" ${off ? 'disabled' : ''} aria-label="Seconds to answer">
      <span class="secs" id="secsLabel">${off ? 'No timer' : `${secs}s`}</span>
      <button class="secondary small ${off ? 'active' : ''}" data-act="notimer">${off ? 'Use timer' : 'No timer'}</button></div>
    <div class="muted set-note" id="secsNote">${timerNote(off ? 0 : secs)}</div>
  </div>`;
}

/** One line for non-hosts, e.g. "3 rounds + final round · 80s to answer". */
function settingsSummary(st) {
  const s = st.settings;
  return `${plural(s.rounds, 'round')}${s.final_round ? ' + final round' : ''}${s.double_points ? ' · double points' : ''} · ${s.answer_secs ? `${s.answer_secs}s to answer` : 'no timer'}`;
}

function timerNote(secs) {
  if (!secs) return 'Answering and voting wait for everyone (or Next).';
  return `${secs}s for both prompts · ${Math.max(10, Math.floor(secs / 4))}s to vote · ${Math.floor(secs / 2)}s for the final`;
}

/** Wire up the settings controls (they're re-rendered, so delegate). */
function bindSettings(send, getState) {
  const current = () => getState() && getState().settings;
  document.addEventListener('click', (e) => {
    const t = e.target.closest('[data-act]');
    if (!t || t.disabled || !current()) return;
    const s = current();
    if (t.dataset.act === 'rounds') send('set_settings', { rounds: s.rounds + +t.dataset.d });
    else if (t.dataset.act === 'final') send('set_settings', { final_round: !s.final_round });
    else if (t.dataset.act === 'double') send('set_settings', { double_points: !s.double_points });
    else if (t.dataset.act === 'notimer') {
      if (s.answer_secs) settingsHtml.last = s.answer_secs;
      send('set_settings', { answer_secs: s.answer_secs ? 0 : (settingsHtml.last || 80) });
    }
  });
  // Show the value while dragging; send it on release.
  document.addEventListener('input', (e) => {
    if (e.target.id !== 'secs') return;
    document.getElementById('secsLabel').textContent = `${e.target.value}s`;
    document.getElementById('secsNote').textContent = timerNote(+e.target.value);
  });
  document.addEventListener('change', (e) => {
    if (e.target.id === 'secs') send('set_settings', { answer_secs: +e.target.value });
  });
}

// ---------------------------------------------------------- score bars

/**
 * Horizontal bars, best first: each player's score before this round (pale)
 * plus what they gained this round (solid), with the numbers written out.
 */
function scoreBarsHtml(st, me = null) {
  const list = standings(st.players);
  const max = Math.max(1, ...list.map((p) => p.score));
  const rows = list.map((p, k) => {
    const before = p.score - p.gained;
    const tip = `${p.name}: ${fmt(before)} before + ${fmt(p.gained)} this round = ${fmt(p.score)}`;
    const seg = (n, cls, delay) => n > 0
      ? `<span class="bseg ${cls}" style="width:${(n / max) * 100}%;animation-delay:${delay}s"></span>` : '';
    return `<div class="bar-row ${p.i === me ? 'me' : ''}" style="--c:${p.color};animation-delay:${k * 0.04}s" title="${esc(tip)}">
      <span class="rank">${p.rank}</span>${avatar(p, 'sm')}<span class="name">${esc(p.name)}</span>
      <span class="track">${seg(before, 'before', 0.2)}${seg(p.gained, 'gained', 0.7)}</span>
      <span class="score">${fmt(p.score)}</span><span class="gain">${p.gained ? `+${fmt(p.gained)}` : ''}</span></div>`;
  }).join('');
  // After the first round there's nothing "before" to tell apart.
  const anyBefore = list.some((p) => p.score > p.gained);
  return `<div class="bars">
    <div class="legend" ${anyBefore ? '' : 'hidden'}><span><i class="key before"></i>Before this round</span><span><i class="key gained"></i>This round</span></div>
    ${rows}</div>`;
}

/** Players sorted by score, best first, with ties sharing a rank. */
function standings(players) {
  const list = players.map((p, i) => ({ ...p, i })).sort((a, b) => b.score - a.score);
  list.forEach((p, k) => { p.rank = k && list[k - 1].score === p.score ? list[k - 1].rank : k + 1; });
  return list;
}

function toast(msg) {
  let el = document.getElementById('toast');
  if (!el) {
    el = document.createElement('div');
    el.id = 'toast';
    document.body.appendChild(el);
  }
  el.textContent = msg;
  el.classList.add('show');
  clearTimeout(el._t);
  el._t = setTimeout(() => el.classList.remove('show'), 2800);
}
