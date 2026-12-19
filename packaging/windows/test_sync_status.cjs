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
