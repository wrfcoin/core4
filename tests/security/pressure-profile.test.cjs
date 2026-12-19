'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const p = require('./lib/ambient-pipeline.cjs');
const profile = require('./lib/pressure-profile.cjs');

test('both collector flows require pinned observation work on 111, including after a restart', async t => {
  const key = crypto.generateKeyPairSync('ed25519');
  const pin = Buffer.from(key.publicKey.export({ format: 'jwk' }).x, 'base64url').toString('hex');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'profiles-'));
  const socket = path.join(dir, 'worker');
  const jobs = [];
  const server = net.createServer({ allowHalfOpen: true }, conn => {
    let text = '';
    conn.on('data', chunk => { text += chunk; });
    conn.on('end', () => {
      const input = JSON.parse(text);
      jobs.push(input);
      const r = { task_id: input.task, worker_id: pin, work_hash: profile.result(input).hash,
        work_factor: input.factor, completed_at: 1800000001, nonce: input.commit };
      conn.end(JSON.stringify({...r,signature:crypto.sign(null,profile.message(r),key.privateKey).toString('hex')}));
    });
  });
  t.after(() => {
    if (server.listening) server.close();
    fs.rmSync(dir,{recursive:true, force:true});
  });
  Object.assign(process.env, { WRFCOIN_CHAIN_ID:'111', WRFCOIN_NETWORK_ID:'mainnet',
    WRFCOIN_GENESIS_HASH:'ab'.repeat(32), WRFCOIN_PRESSURE_SOCKET:socket,
    WRFCOIN_PRESSURE_WORKER_PUBKEY:pin });
  const info = { chain_id:'111', network_id:'mainnet', genesis_hash:'0x'+'ab'.repeat(32),
    sync_status:'synced', chain_height:500, weather_work:{required:true,task:profile.TASK,work_factor:1000} };
  const posts = [];
  const opts = {
    stateFilePath:path.join(dir,'pending.json'),
    timestamp:1800000000, nonce:'fixture', commitBlockHeight:500, currentBlockHeight:501,
    signingKey:p.keyPairFromSeed(crypto.randomBytes(32)),
    httpGet:async (_host,_port,url)=> {
      assert.equal(url,'/network/info'); return {status:200,data:info};
    },
    httpPost:async (_host,_port,url,body)=>{posts.push({url,body});return {status:201,data:{}};},
  };
  const reading = {pressure_hpa:1013.25,temperature_c:12};
  const noPressure = await p.submitContributionCommit({temperature_c:1}, 'mock-one', 'sender', opts);
  assert.equal(noPressure.detail.error,'PRESSURE_FIELD_MISSING');
  const send = async () => p.submitCommitReveal(reading,'mock-one','sender',opts);
  assert.equal((await send()).ok,false);
  assert.equal(posts.length,0);
  server.listen(socket); await once(server,'listening');
  info.network_id = 'testnet';
  assert.equal((await send()).ok,false);
  info.network_id = 'mainnet';
  info.sync_status = 'syncing';
  assert.equal((await send()).ok,false);
  assert.equal(jobs.length,0);
  info.sync_status = 'synced';
  assert.equal((await send()).ok,true);
  assert.equal(jobs.length,1);
  const result = await p.submitCommitForAttestation(reading,'mock-two','sender',opts);
  assert.equal(result.ok,true);
  assert.equal(jobs.length,2);
  server.close();
  await once(server,'close');
  const restored = p.loadPendingRevealEntries(opts.stateFilePath);
  assert.equal(restored.length,1);
  assert.equal(restored[0].compute_receipt.nonce, restored[0].commit_hash);
  assert.equal((await p.processPendingReveals(opts)).revealed,1);
  assert.equal(posts.length,4);
  for (const i of [0,1]) {
    const item = posts[2*i+1].body;
    assert.deepEqual(Object.keys(jobs[i]).sort(),['commit','factor','height','pa','task']);
    assert.equal(item.compute_receipt.nonce,posts[2*i].body.commit_hash);
    assert.equal(profile.verified(jobs[i],item.compute_receipt,pin).pressureProfile.pressurePa,101325);
  }
  assert.notEqual(jobs[0].commit,jobs[1].commit);
  server.listen(socket);
  await once(server, 'listening');
  const pending = await p.submitCommitForAttestation(reading, 'mock-three', 'sender', opts);
  assert.equal(pending.ok, true);
  const [damaged] = p.loadPendingRevealEntries(opts.stateFilePath);
  damaged.compute_receipt.signature = '0'.repeat(128);
  p.savePendingRevealEntries(opts.stateFilePath, [damaged]);
  server.close();
  await once(server, 'close');
  assert.equal((await p.processPendingReveals(opts)).failed, 1);
  assert.equal(p.loadPendingRevealEntries(opts.stateFilePath).length, 1);
  assert.equal(posts.length, 5);
  server.listen(socket);
  await once(server, 'listening');
  assert.equal((await p.processPendingReveals(opts)).revealed, 1);
  assert.equal(p.loadPendingRevealEntries(opts.stateFilePath).length, 0);
  assert.equal(posts.length, 6);
  assert.equal(jobs.length, 4);
  assert.deepEqual(jobs[2], jobs[3]);
  assert.equal(profile.verified(jobs[3], posts[5].body.compute_receipt, pin)
    .computeReceipt.nonce, posts[4].body.commit_hash);

  Object.assign(process.env,{ WRFCOIN_CHAIN_ID:'888',WRFCOIN_NETWORK_ID:'testnet' });
  assert.equal((await send()).ok,true);
  assert.equal(posts.at(-1).body.compute_receipt,undefined);
  assert.equal(jobs.length,4);
});
