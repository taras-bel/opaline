// meteor-shower — the deterministic rules module. NO DOM, NO canvas:
// this file is the game as mathematics, runnable in the browser AND in
// the studio's headless simulator. The renderer reads this state; the
// rules never read the renderer. Single source of truth, by design.

export function setup(random) {
  return {
    t: 0,
    score: 0,
    over: false,
    player: { x: 320, w: 44 },
    meteors: [],
    spawnIn: 30,
    randomState: random, // the caller's seeded source — used, never replaced
    params: { speed: 1.0, spawnRate: 1.0 },
    width: 640,
    height: 480,
    groundY: 440
  };
}

export function validateAction(state, action) {
  if (state.over) return false;
  return ['left', 'right', 'none', 'idle'].indexOf(action.type) !== -1;
}

export function applyAction(state, action) {
  if (state.over) return state;
  var speed = 8;
  if (action.type === 'left') state.player.x -= speed;
  if (action.type === 'right') state.player.x += speed;
  state.player.x = Math.max(state.player.w / 2, Math.min(state.width - state.player.w / 2, state.player.x));

  state.t += 1;
  state.score = state.t;

  // spawn schedule — seeded random, so the simulator and the browser
  // see the SAME meteor field when the seed matches.
  state.spawnIn -= 1;
  if (state.spawnIn <= 0) {
    var r = state.randomState();
    state.meteors.push({ x: 20 + r * (state.width - 40), y: -20, vy: 2.4 * state.params.speed + r });
    state.spawnIn = Math.max(8, Math.round(30 / state.params.spawnRate));
  }

  // fall
  for (var i = 0; i < state.meteors.length; i++) {
    state.meteors[i].y += state.meteors[i].vy;
  }
  // cull the fallen
  state.meteors = state.meteors.filter(function(m) { return m.y < state.height + 30; });

  // collision — circle-ish against the player's bar at ground line
  for (var j = 0; j < state.meteors.length; j++) {
    var m = state.meteors[j];
    if (m.y > state.groundY - 12 && m.y < state.groundY + 12 &&
        Math.abs(m.x - state.player.x) < state.player.w / 2 + 10) {
      state.over = true;
    }
  }
  return state;
}

export function isGameOver(state) {
  return state.over || state.t >= 2000; // survival cap: 2000 ticks = victory lap complete
}

export function viewFor(state) {
  return {
    t: state.t,
    score: state.score,
    over: state.over,
    playerX: Math.round(state.player.x),
    meteors: state.meteors.length,
    won: !state.over && state.t >= 2000
  };
}

// The reference route: a simple survival policy — dodge toward the
// largest gap. It is deliberately beatable; its purpose is proving the
// game is winnable at all, not playing optimally.
export function referenceRoute() {
  return null; // the route is a POLICY, see referencePilot — routes that
               // react to state cannot be static action lists
}

export function referencePilot(state) {
  // Dodge: if the nearest falling meteor is close to our x, step away.
  var threat = null;
  var bestDist = 9999;
  for (var i = 0; i < state.meteors.length; i++) {
    var m = state.meteors[i];
    if (m.y > 100 && m.y < state.groundY) {
      var d = Math.abs(m.x - state.player.x);
      if (d < bestDist) { bestDist = d; threat = m; }
    }
  }
  if (threat && bestDist < 70) {
    return { type: threat.x < state.player.x ? 'right' : 'left' };
  }
  return { type: 'none' };
}
