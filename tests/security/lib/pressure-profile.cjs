'use strict';

// All paths below operate on public, committed inputs. No location or device
// identifier is part of a job. See README.md for units and exact rounding.
const { createHash, createPublicKey, verify } = require('node:crypto');
const { createConnection } = require('node:net');
const TASK = 'pressure-profile-v1';
const HEX = /^[0-9a-f]{64}$/;
const TIERS = [[0, 1000], [1000, 2000], [5000, 4000], [25000, 24000],
  [100000, 120000], [500000, 480000], [1000000, 960000], [5000000, 2880000], [10000000, 14400000]];
const tables = new Map();

function check(ok) {
  if (!ok) throw new Error('Invalid pressure profile request or result');
}

function pressurePa(value) {
  check(typeof value === 'number' && Number.isFinite(value) && value > 0);
  const match = /^(\d+)(?:\.(\d+))?$/.exec(String(value));
  check(match);
  const digits = (match[2] || '').padEnd(3, '0');
  const pa = Number(match[1]) * 100 + Number(digits.slice(0, 2)) + Number(digits[2] >= '5');
  check(Number.isSafeInteger(pa) && pa >= 30000 && pa <= 120000);
  return pa;
}

function factorAt(height) {
  check(Number.isSafeInteger(height) && height >= 0);
  return TIERS.reduce((current, [start, factor]) => height >= start ? factor : current, 1000);
}

function jobForNode(info, genesis, commit, hpa) {
  check(info?.chain_id === '111' && info.network_id === 'mainnet' && info.sync_status === 'synced');
  check(typeof genesis === 'string' && typeof info.genesis_hash === 'string');
  const pinned = genesis.replace(/^0x/, '').toLowerCase();
  check(HEX.test(pinned) && !/^0+$/.test(pinned) && info.genesis_hash.replace(/^0x/, '').toLowerCase() === pinned);
  const input = job(commit, pressurePa(hpa), info.chain_height);
  check(info.weather_work?.task === TASK && info.weather_work.required === true
    && info.weather_work.work_factor === input.factor);
  return input;
}

// The protocol requires a current resolution even if the reveal crosses a
// tier. Prepare for a full commit window in the pool and another before
// expiry. The 720-second commit window has a three-block minimum.
function preparedFactor(earliest) {
  const window = Math.max(3, Math.floor(factorAt(earliest) / 20000));
  return factorAt(earliest + 2 * window);
}

function job(commit, pa, height) {
  check(Number.isSafeInteger(height) && height >= 1);
  check(typeof commit === 'string' && HEX.test(commit));
  check(Number.isInteger(pa) && pa >= 30000 && pa <= 120000);
  return { task: TASK, commit, pa, height, factor: preparedFactor(height + 1) };
}

function validateJob(input) {
  check(input && Object.keys(input).sort().join() === 'commit,factor,height,pa,task');
  check(Number.isSafeInteger(input.height) && input.height >= 1);
  const expected = job(input.commit, input.pa, input.height);
  check(input.task === TASK && input.factor === expected.factor);
  return expected;
}

// At most one table per fixed tier. It contains no reading, commitment,
// result or signature. Every call still computes all observation values.
function ratios(factor, reuse) {
  if (reuse && tables.has(factor)) return tables.get(factor);
  check(TIERS.some(([, f]) => f === factor));
  const m = factor / 1000;
  const k = 2n * 28705n * 28815n * 10n * BigInt(m);
  const a = k - 980665n;
  const b = k + 980665n;
  const half = b / 2n;
  const levels = [];
  let r = 1000000000000000n;
  for (let z = 1; z <= 1000; z++) {
    for (let j = 0; j < m; j++) r = (r * a + half) / b;
    levels.push(r);
  }
  if (reuse) tables.set(factor, levels);
  return levels;
}

function result(input, reuse = false) {
  const { pa, commit, factor } = validateJob(input);
  const data = Buffer.alloc(8016);
  data.writeBigUInt64BE(BigInt(factor), 0);
  data.writeBigUInt64BE(BigInt(pa), 8);
  const levels = ratios(factor, reuse);
  for (let z = 0; z < 1000; z++) {
    const pressure = (BigInt(pa) * levels[z] + 500000000n) / 1000000000n;
    data.writeBigUInt64BE(pressure, 16 + z * 8);
  }
  const hash = createHash('sha3-256').update(TASK + '\0').update(Buffer.from(commit, 'hex')).update(data).digest('hex');
  return { hash, microPa: [100, 500, 1000].map(z => Number(data.readBigUInt64BE(16 + (z - 1) * 8))) };
}

function message(r) {
  const { task_id, worker_id, work_hash, work_factor, completed_at, nonce } = r;
  const payload = JSON.stringify({ task_id, worker_id, work_hash, work_factor, completed_at, nonce });
  const digest = createHash('sha3-256').update(payload).digest('hex');
  return Buffer.from(['wrfcoin-sign-v1', 'wrfcoin.compute_receipt.v1', '111', 'mainnet',
    worker_id, completed_at, nonce, digest].join('|'));
}

function verified(input, r, pin) {
  check(typeof pin === 'string' && HEX.test(pin) && !/^0+$/.test(pin));
  check(r && Object.keys(r).sort().join() === 'completed_at,nonce,signature,task_id,work_factor,work_hash,worker_id');
  check(r.worker_id === pin && r.task_id === TASK && r.nonce === input.commit && r.work_factor === input.factor);
  check(Number.isSafeInteger(r.completed_at) && r.completed_at > 0);
  check(typeof r.signature === 'string' && /^[a-f0-9]{128}$/.test(r.signature));
  const expected = result(input, true);
  check(r.work_hash === expected.hash);
  const key = createPublicKey({ format: 'jwk', key: { kty: 'OKP', crv: 'Ed25519',
    x: Buffer.from(pin, 'hex').toString('base64url') } });
  check(verify(null, message(r), key, Buffer.from(r.signature, 'hex')));
  return { computeReceipt: r, pressureProfile: { pressurePa: input.pa, heightsM: [100, 500, 1000],
    microPa: expected.microPa } };
}

// Recover an already included result using the original inclusion height.
// Do not reinterpret it at the current tip or re-sign it with a fresh time.
function recover(input, receipt, height, pin) {
  check(Number.isSafeInteger(height) && height > 0 && height <= input.height);
  check(receipt && (receipt.work_factor === factorAt(height) ||
    receipt.work_factor === preparedFactor(height)));
  // Reproduce the verified tier directly. The job height is not signed.
  // Its value here selects the exact resolution from the included result.
  const [start] = TIERS.find(([, factor]) => factor === receipt.work_factor);
  const original = job(input.commit, input.pa, Math.max(1, start));
  return verified(original, receipt, pin);
}

function requestReceipt(input, path, pin) {
  validateJob(input);
  check(typeof path === 'string' && path.startsWith('/') && typeof pin === 'string' && HEX.test(pin));
  return new Promise((resolve, reject) => {
    const socket = createConnection({ path });
    const chunks = [];
    const fail = () => { socket.destroy(); reject(new Error('Pressure worker unavailable or response refused')); };
    const timer = setTimeout(fail, 12000);
    socket.once('close', () => clearTimeout(timer));
    socket.once('error', fail);
    socket.once('connect', () => socket.end(JSON.stringify(input) + '\n'));
    let size = 0;
    socket.on('data', chunk => {
      size += chunk.length;
      if (size > 2048) return fail();
      chunks.push(chunk);
    });
    socket.once('end', () => {
      try { resolve(verified(input, JSON.parse(Buffer.concat(chunks).toString('utf8')), pin)); }
      catch { fail(); }
    });
  });
}

module.exports = { TASK, jobForNode, job, validateJob, result, message, verified, recover, pressurePa, factorAt, requestReceipt };
