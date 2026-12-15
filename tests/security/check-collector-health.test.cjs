'use strict';

const assert = require('assert');
const fs = require('fs');
const http = require('http');
const os = require('os');
const path = require('path');

const {
    getCollectorHealthPath,
    loadCollectorHealth,
    recordCollectorHealth,
} = require('./lib/ambient-pipeline.cjs');
const {
    checkExternalDns,
    checkExternalFetch,
    checkNodeHealth,
    checkLastCommitAge,
    runHealthCheck,
} = require('./check-collector-health.cjs');

let passed = 0;
let failed = 0;

async function runTest(name, fn) {
    try {
        await fn();
        console.log(`  ok - ${name}`);
        passed++;
    } catch (err) {
        console.error(`  FAIL - ${name}: ${err && err.stack ? err.stack : err}`);
        failed++;
    }
}

function mkTmpDir() {
    return fs.mkdtempSync(path.join(os.tmpdir(), 'collector-health-test-'));
}

async function main() {
    console.log('collector real-path healthcheck tests\n');

    await runTest('recordCollectorHealth writes atomically and preserves prior fields', () => {
        const dir = mkTmpDir();
        try {
            const stateFilePath = path.join(dir, 'pending-reveals.json');
            const healthPath = getCollectorHealthPath({ stateFilePath });
            assert.strictEqual(healthPath, path.join(dir, 'collector-health.json'));

            recordCollectorHealth({ last_commit_ok_at_ms: 1_700_000_000_000 }, { stateFilePath, nowMs: 1_700_000_000_100 });
            recordCollectorHealth({ last_mined_at_ms: 1_700_000_010_000 }, { stateFilePath, nowMs: 1_700_000_010_100 });

            const loaded = loadCollectorHealth({ stateFilePath });
            assert.strictEqual(loaded.last_commit_ok_at_ms, 1_700_000_000_000);
            assert.strictEqual(loaded.last_mined_at_ms, 1_700_000_010_000);
            assert.strictEqual(loaded.updated_at_ms, 1_700_000_010_100);
        } finally {
            fs.rmSync(dir, { recursive: true, force: true });
        }
    });

    await runTest('checkExternalDns fails on stale DNS error (EAI_AGAIN / ENOTFOUND)', async () => {
        const res = await checkExternalDns({
            dnsHost: 'rt.ambientweather.net',
            lookupFn: async () => {
                const err = new Error('getaddrinfo EAI_AGAIN rt.ambientweather.net');
                err.code = 'EAI_AGAIN';
                throw err;
            },
        });
        assert.strictEqual(res.ok, false);
        assert.strictEqual(res.reason, 'EAI_AGAIN');
    });

    await runTest('checkExternalDns passes when resolver returns an address', async () => {
        const res = await checkExternalDns({
            dnsHost: 'rt.ambientweather.net',
            lookupFn: async () => ({ address: '203.0.113.10', family: 4 }),
        });
        assert.strictEqual(res.ok, true);
    });

    await runTest('checkExternalFetch fails on 5xx and transport error, falls back to GET on 405', async () => {
        const errRes = await checkExternalFetch({
            requestFn: async () => { throw new Error('ECONNRESET'); },
        });
        assert.strictEqual(errRes.ok, false);

        const fiveHundred = await checkExternalFetch({
            requestFn: async () => ({ status: 503 }),
        });
        assert.strictEqual(fiveHundred.ok, false);

        const methods = [];
        const fallbackOk = await checkExternalFetch({
            requestFn: async (_url, method) => {
                methods.push(method);
                return method === 'HEAD' ? { status: 405 } : { status: 200 };
            },
        });
        assert.strictEqual(fallbackOk.ok, true);
        assert.deepStrictEqual(methods, ['HEAD', 'GET']);
    });

    await runTest('checkNodeHealth hits real local HTTP /health and rejects non-200', async () => {
        let code = 200;
        const server = http.createServer((req, res) => {
            res.statusCode = req.url === '/health' ? code : 404;
            res.end('ok');
        });
        await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
        const { port } = server.address();
        try {
            const ok = await checkNodeHealth({ nodeHost: '127.0.0.1', nodePort: String(port) });
            assert.strictEqual(ok.ok, true);
            assert.strictEqual(ok.status, 200);

            code = 503;
            const bad = await checkNodeHealth({ nodeHost: '127.0.0.1', nodePort: String(port) });
            assert.strictEqual(bad.ok, false);
            assert.strictEqual(bad.status, 503);
        } finally {
            await new Promise((resolve) => server.close(resolve));
        }
    });

    await runTest('checkLastCommitAge fails when missing or stale, passes when fresh', () => {
        const dir = mkTmpDir();
        try {
            const healthFilePath = path.join(dir, 'collector-health.json');
            const nowMs = 1_700_000_000_000;

            const missing = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs, maxCommitAgeSecs: 600 });
            assert.strictEqual(missing.ok, false);
            assert.strictEqual(missing.reason, 'no_recorded_commit');

            recordCollectorHealth({ last_commit_ok_at_ms: nowMs - 120_000 }, { healthFilePath, nowMs });
            const fresh = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs, maxCommitAgeSecs: 600 });
            assert.strictEqual(fresh.ok, true);
            assert.strictEqual(fresh.source, 'collector-health.json');
            assert.strictEqual(fresh.age_secs, 120);

            const stale = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs: nowMs + 700_000, maxCommitAgeSecs: 600 });
            assert.strictEqual(stale.ok, false);
            assert.strictEqual(stale.reason, 'last_commit_stale');

            // Default window is 1800 s (30 min) so a quiet station (e.g. 15 min between new readings) does not flap.
            const quietDefault = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs: nowMs + 900_000 });
            assert.strictEqual(quietDefault.ok, true);
            assert.strictEqual(quietDefault.max_age_secs, 1800);

            const staleDefault = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs: nowMs + 1_900_000 });
            assert.strictEqual(staleDefault.ok, false);
            assert.strictEqual(staleDefault.reason, 'last_commit_stale');
            assert.strictEqual(staleDefault.max_age_secs, 1800);
        } finally {
            fs.rmSync(dir, { recursive: true, force: true });
        }
    });

    await runTest('checkLastCommitAge falls back to last-submitted-ts*.txt mtime when health file absent', () => {
        const dir = mkTmpDir();
        try {
            const healthFilePath = path.join(dir, 'collector-health.json');
            const wm = path.join(dir, 'last-submitted-ts-PWS-TEST-01.txt');
            fs.writeFileSync(wm, '1700000000000\n');
            const mtime = fs.statSync(wm).mtimeMs;

            const fresh = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs: mtime + 60_000, maxCommitAgeSecs: 600 });
            assert.strictEqual(fresh.ok, true);
            assert.strictEqual(fresh.source, 'watermark-mtime');

            const stale = checkLastCommitAge({ healthFilePath, watermarkDirs: [dir], nowMs: mtime + 900_000, maxCommitAgeSecs: 600 });
            assert.strictEqual(stale.ok, false);
            assert.strictEqual(stale.reason, 'last_commit_stale');
        } finally {
            fs.rmSync(dir, { recursive: true, force: true });
        }
    });

    await runTest('runHealthCheck aggregates all four real-path checks and fails if any one fails', async () => {
        const dir = mkTmpDir();
        try {
            const healthFilePath = path.join(dir, 'collector-health.json');
            const nowMs = 1_700_000_000_000;
            recordCollectorHealth({ last_commit_ok_at_ms: nowMs - 30_000 }, { healthFilePath, nowMs });

            const allGood = await runHealthCheck({
                healthFilePath,
                watermarkDirs: [dir],
                nowMs,
                maxCommitAgeSecs: 600,
                lookupFn: async () => ({ address: '203.0.113.10', family: 4 }),
                requestFn: async () => ({ status: 200 }),
                nodeRequestFn: async () => ({ status: 200 }),
            });
            assert.strictEqual(allGood.ok, true);

            const dnsBad = await runHealthCheck({
                healthFilePath,
                watermarkDirs: [dir],
                nowMs,
                maxCommitAgeSecs: 600,
                lookupFn: async () => { throw new Error('EAI_AGAIN'); },
                requestFn: async () => ({ status: 200 }),
                nodeRequestFn: async () => ({ status: 200 }),
            });
            assert.strictEqual(dnsBad.ok, false);
            assert.strictEqual(dnsBad.checks.dns.ok, false);
        } finally {
            fs.rmSync(dir, { recursive: true, force: true });
        }
    });

    console.log(`\n${passed} passed`);
    if (failed > 0) process.exit(1);
}

main().catch((err) => {
    console.error(err);
    process.exit(1);
});
