// Run with node --test packaging/windows/test_sync_status.cjs. No network or browser.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const html = fs.readFileSync(
  path.join(
    __dirname,
    '../../native-chain/src/bin/launch_api/routes/status_page.html'
  ),
  'utf8'
);
const js = html.split('<script>')[1].split('</script>')[0];

function dashboard() {
  const elements = {};
  const get = id =>
    (elements[id] ||= {
      textContent: '',
      style: {},
      appendChild() {},
      setAttribute() {},
      removeAttribute() {},
      addEventListener() {},
      classList: { toggle() {}, add() {}, remove() {} },
      dataset: {},
    });
  const context = vm.createContext({
    document: {
      createElement: () => ({}),
      getElementById: get,
      addEventListener() {},
      hidden: true,
    },
    location: { hash: '' },
    setInterval() {},
    setTimeout() {},
    clearTimeout() {},
    sessionStorage: {
      getItem() {
        return null;
      },
    },
  });
  vm.runInContext(js.replace(/renderAll\(\);\s*tick\(\);\s*$/, ''), context);
  const run = expr => vm.runInContext(expr, context);
  const render = (height, peers, target, state, status = 'syncing') => {
    context.sync = {
      chain_height: height,
      peer_count: peers,
      sync_status: status,
      p2p_sync: { local_height: height, target_height: target, state },
    };
    context.stats = {
      connected_peers: peers,
      bootstrap_retry_after_secs: 24,
      sync_pending_ranges: 2,
      sync_transport_failures: 6,
      sync_in_flight_ranges: state === 'downloading' ? 1 : 0,
    };
    run('last.sync=sync; last.stats=stats; renderHero(); renderChain()');
    return get('sync-text').textContent + ' ' + get('sync-detail').textContent;
  };
  return { get, run, render };
}

test('offline with a remembered target never claims download or freshness', () => {
  const { render, get } = dashboard();
  assert.match(render(1200, 0, 1243, 'idle', 'synced'), /Reconnecting.*24s/);
  assert.notEqual(get('chain-pill').textContent, 'synced');
  assert.equal(get('sync-pct').textContent, '');
  assert.match(render(1200, 0, 1200, 'complete', 'synced'), /Reconnecting/);
});
test('blocked, retrying and applying are distinct', () => {
  const { render, get } = dashboard();
  assert.match(render(1200, 2, 1243, 'idle'), /Waiting.*43 blocks/);
  assert.match(render(1200, 2, 1243, 'downloading'), /current target/);
  assert.match(render(1200, 0, 1243, 'validation_halted'), /Sync stopped/);
  assert.match(render(1200, 2, 1243, 'stalled'), /missing block/);
  assert.match(render(1200, 2, 1200, 'complete', 'synced'), /Up to date/);
  render(1200, 2, 1201, 'downloading');
  assert.notEqual(get('sync-pct').textContent, '100.0%');
});
test('a long pause clears the old rate and ETA', () => {
  const { run, render } = dashboard();
  // Fixed clock: the second sample lands exactly 60 s after the first, the
  // longest gap that still counts as one run. Reading the real clock here let
  // a 1 ms tick push the gap past 60 s and reset the samples (flaky in CI).
  const t0 = 1_700_000_000_000;
  run(`samples.push({t:${t0 - 60000},h:100}); recordHeight(150, ${t0})`);
  assert.match(render(150, 1, 200, 'downloading'), /about 1m/);
  run(`recordHeight(151, ${t0 + 3600000})`);
  assert.equal(run('blocksPerMinute()'), null);
  assert.doesNotMatch(render(151, 1, 200, 'downloading'), /about/);
});
test('a polling attester with historical inclusion can still be catching up', () => {
  const { run, render, get } = dashboard();
  run(
    "last.attester={status:'attesting',attester_polling:true,attestations_in_window:2,attester_last_poll_secs_ago:4}"
  );
  render(1200, 0, 1243, 'idle');
  assert.match(get('attester-title').textContent, /Waiting for sync/);
  render(1243, 1, 1243, 'complete', 'synced');
  assert.match(get('attester-title').textContent, /included/i);
});

test('a stale peer can be reported separately while others stay connected', () => {
  const { run, render, get } = dashboard();
  render(1243, 2, 1243, 'complete', 'synced');
  run('last.stats.sync_stale_advertisements=1; renderHero()');
  assert.match(get('sync-detail').textContent, /1 peer has not updated/);
  run('failed.stats=503; renderHero()');
  assert.match(get('sync-text').textContent, /Checking sync status/);
  assert.doesNotMatch(get('sync-detail').textContent, /1 peer has not updated/);
});

test('stuck is told apart from slow, offline and halted', () => {
  const { run, render, get } = dashboard();
  const at = (secs, peers, state, extra = '') => {
    run(
      `last.sync.progress={no_progress_secs:${secs},import_refused:null,sync_reset:null${extra}}; renderHero(); renderChain()`
    );
    return get('sync-text').textContent + ' | ' + get('sync-detail').textContent;
  };
  render(66203, 3, 66900, 'downloading');
  // A block every 12 s, or even one in nine minutes, is slow and not stuck.
  assert.doesNotMatch(at(12), /Stuck/);
  assert.doesNotMatch(at(599), /Stuck/);
  assert.equal(get('chain-pill').textContent, 'catching up');
  assert.match(at(2520), /^Stuck at block 66,203 for 42 minutes \| .*connected to 3 other nodes and knows of blocks up to 66,900, but/);
  assert.equal(get('chain-pill').textContent, 'stuck');
  // A refusal is not something a restart cures.
  assert.match(at(2520, 3, '', ",import_refused:'local_failure'"), /a restart will not help/);
  // Offline and halted keep their own words, whatever the clock says.
  render(66203, 0, 66900, 'downloading');
  assert.match(at(2520), /^Reconnecting at block/);
  render(66203, 3, 66900, 'validation_halted');
  assert.match(at(2520), /^Sync stopped at block/);
  // Nothing ahead: never stuck.
  render(66900, 3, 66900, 'complete', 'synced');
  assert.match(at(2520), /^Up to date/);
});
test('what the node and the background check did is shown', () => {
  const { run, render, get } = dashboard();
  const show = progress => {
    run(`last.sync.progress={no_progress_secs:0,import_refused:null,${progress}}; renderHero()`);
    return get('recovery-note').textContent + ' | ' + get('background-note').textContent;
  };
  render(66300, 3, 66300, 'complete', 'synced');
  assert.equal(show('sync_reset:null,auto_restart:null,background_check:null'), ' | ');
  assert.equal(get('recovery-note').hidden, true);
  assert.equal(get('background-note').hidden, true);
  const t = 'Date.now()/1000-7230';
  assert.match(show(`sync_reset:{last_reset_unix:${t},last_height:66203}`), /download 2h 0m ago, because it was stuck at block 66,203\./);
  assert.match(show(`auto_restart:{last_restart_unix:${t}}`), /started the node 2h 0m ago, because it had crashed\./);
  assert.match(show('background_check:{recovery:false,attester:false}'), /check: off\..*Crash Recovery On/);
  const on = show(`background_check:{recovery:true,attester:false,last_check_unix:Date.now()/1000-120}`);
  assert.match(on, /check: on\..*starts the node again if it crashed\. Last check 2m 0s ago\..*Crash Recovery Off\.$/);
  assert.doesNotMatch(on, /attester/);
  assert.match(show('background_check:{recovery:true,attester:true}'), /crashed and starts the attester.*not run yet/);
  assert.equal(get('background-note').hidden, false);
  // A failed read shows no old news as current.
  run('failed.sync=503; renderHero()');
  assert.equal(get('background-note').textContent + get('recovery-note').textContent, '');
});
test('a stuck page says what happens next', () => {
  const { run, render, get } = dashboard();
  render(66203, 3, 66900, 'downloading');
  const next = reset => {
    run(`last.sync.progress={no_progress_secs:900,import_refused:null,sync_reset:${reset}}; renderHero()`);
    return get('sync-detail').textContent;
  };
  assert.match(next('{gave_up:false}'), /restarts its download by itself/);
  assert.match(next('{gave_up:true}'), /stopped trying. Stop the node and start it again/);
  assert.match(next('null'), /Stop the node and start it again/);
});

test('delivery failures and pending requests never claim a download restart', () => {
  const { run, render, get } = dashboard();
  render(66203, 3, 66900, 'downloading');
  for (const delivery of ['pending', 'refused']) {
    run(`last.sync.progress={no_progress_secs:1850,import_refused:null,
      sync_reset:{delivery:'${delivery}',gave_up:false,last_reset_unix:null}}; renderHero()`);
    const note = get('recovery-note').textContent;
    assert.match(note, delivery === 'pending' ? /waiting for confirmation/i : /not applied/i);
    assert.doesNotMatch(note, /last restarted/);
    assert.doesNotMatch(get('sync-detail').textContent, /restarts its download by itself/);
  }
  assert.match(run("recoveryNote({sync_reset:{delivery:'applied',last_reset_unix:1}})"), /last restarted/);
});

for (const delivery of ['refused', 'pending']) {
  test('manual action after bounded ' + delivery + ' delivery without an applied restart', () => {
    const { run, render, get } = dashboard();
    render(100, 2, 108, 'downloading');
    run(`last.sync.progress={no_progress_secs:2000,import_refused:null,
      sync_reset:{delivery:'${delivery}',manual_restart:true,gave_up:false,last_reset_unix:null}}; renderHero()`);
    for (const id of ['sync-detail', 'recovery-note']) {
      const message = get(id).textContent;
      assert.match(message, /Stop the node and start it again/);
      assert.doesNotMatch(message, /last restarted|3 times|will retry|waiting for confirmation/i);
    }
  });
}
test('a reservation surviving restart has no live reply', () => {
  const { run, render, get } = dashboard();
  render(100, 2, 108, 'downloading');
  run("last.sync.progress={no_progress_secs:1900,sync_reset:{delivery:'unknown',gave_up:false}}; renderHero()");
  for (const id of ['sync-detail', 'recovery-note']) {
    assert.match(get(id).textContent, /outcome (is )?unknown/i);
    assert.doesNotMatch(get(id).textContent, /waiting for confirmation|last restarted/i);
  }
});

test('silent network publisher never looks healthy or promises a download restart', () => {
  const { run, render, get } = dashboard();
  for (const [peers, target] of [[2, 108], [0, 108], [1, 100]]) {
    render(100, peers, target, 'idle', 'synced');
    run('last.sync.progress={publisher_stalled:true,no_progress_secs:2100}; renderHero(); renderChain()');
    assert.equal(get('chain-pill').textContent, 'stuck');
    assert.match(get('sync-text').textContent, /Network task stopped responding/);
    assert.match(get('sync-detail').textContent, /Stop the node and start it again/);
    assert.doesNotMatch(get('sync-detail').textContent, /connected to|by itself|Up to date/);
    assert.equal(get('fact-peers').textContent, '—');
    assert.equal(get('st-peers-hint').textContent, 'no recent update');
  }
  render(100, 2, 108, 'validation_halted');
  run('last.sync.progress={publisher_stalled:true}; renderHero(); renderChain()');
  assert.equal(get('chain-pill').textContent, 'halted');
  assert.doesNotMatch(get('sync-detail').textContent, /start it again/);
});

test('a level peer and remembered target keep the observed stall visible', () => {
  const { run, render, get } = dashboard();
  render(100, 1, 108, 'idle');
  run('last.sync.progress={no_progress_secs:2400,peer_ahead:false,publisher_stalled:false,sync_reset:{gave_up:false}}; renderHero()');
  assert.match(get('sync-text').textContent, /Stuck at block 100 for 40 minutes/);
  assert.match(get('sync-detail').textContent, /No connected peer has recently reported/);
  assert.doesNotMatch(get('sync-detail').textContent, /by itself/);
  assert.match(render(108, 1, 108, 'complete', 'synced'), /Up to date/);
});
