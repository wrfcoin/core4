'use strict';

/**
 * Real-path Docker HEALTHCHECK for weather-collector and weather-collector-multi.
 *
 * Replaces the vacuous `pgrep -f fetch-ambient-weather*.cjs` probe (which matched
 * the outer `/bin/sh -c "while true; ..."` wrapper even when DNS failed for 6 days).
 *
 * Verifies four real conditions:
 *   1. External DNS resolution (default: rt.ambientweather.net)
 *   2. External HTTPS reachability (TLS + HTTP status < 500, no API keys sent)
 *   3. Local WRFCoin node /health (HTTP 200)
 *   4. Age of the last successful commit accepted by the node mempool
 *      (collector-health.json, with fallback to last-submitted-ts*.txt mtime
 *      for older collector pins). Note: this measures node mempool acceptance
 *      (`POST /transactions/commit`), NOT on-chain block inclusion; independent
 *      block-inclusion staleness is monitored by chain-ops-exporter
 *      (`StationOnChainReadingStale`). The default window is 1800 s (30 min,
 *      tunable via COLLECTOR_HEALTH_MAX_COMMIT_AGE_SECS) so stations that
 *      legitimately have no new reading for 10–25 min do not flap unhealthy.
 *
 * Exits 0 only when all checks pass; exits 1 otherwise. Prints one compact JSON
 * line with no secrets or env values.
 */

const dns = require('dns');
const fs = require('fs');
const http = require('http');
const https = require('https');
const path = require('path');

const {
    getCollectorHealthPath,
    getPendingRevealsPath,
    loadCollectorHealth,
} = require('./lib/ambient-pipeline.cjs');

const DEFAULT_DNS_HOST = 'rt.ambientweather.net';
const DEFAULT_FETCH_URL = 'https://rt.ambientweather.net/';
const DEFAULT_MAX_COMMIT_AGE_SECS = 1800; // 30 min: avoids noise when a station has no new reading for 10-25 min; on-chain inclusion is checked separately at 1h by chain-ops-exporter
const DEFAULT_DNS_TIMEOUT_MS = 4000;
const DEFAULT_FETCH_TIMEOUT_MS = 5000;
const DEFAULT_NODE_TIMEOUT_MS = 3000;

function parsePositiveInt(raw, fallback) {
    const n = Number.parseInt(String(raw ?? ''), 10);
    return Number.isFinite(n) && n > 0 ? n : fallback;
}

function withTimeout(promise, ms, label) {
    let timer = null;
    const timeout = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`${label}_timeout_${ms}ms`)), ms);
        if (typeof timer.unref === 'function') timer.unref();
    });
    return Promise.race([promise, timeout]).finally(() => {
        if (timer) clearTimeout(timer);
    });
}

async function checkExternalDns(options = {}) {
    const host = options.dnsHost || process.env.COLLECTOR_HEALTH_DNS_HOST || DEFAULT_DNS_HOST;
    const timeoutMs = parsePositiveInt(
        options.dnsTimeoutMs ?? process.env.COLLECTOR_HEALTH_DNS_TIMEOUT_MS,
        DEFAULT_DNS_TIMEOUT_MS,
    );
    const lookupFn = options.lookupFn || ((h) => dns.promises.lookup(h));
    try {
        const res = await withTimeout(Promise.resolve().then(() => lookupFn(host)), timeoutMs, 'dns');
        const address = typeof res === 'string' ? res : res && res.address;
        if (!address) {
            return { ok: false, host, reason: 'empty_dns_result' };
        }
        return { ok: true, host };
    } catch (err) {
        return { ok: false, host, reason: err && (err.code || err.message) ? String(err.code || err.message) : 'dns_failed' };
    }
}

function defaultHttpRequest(urlStr, method, timeoutMs) {
    return new Promise((resolve, reject) => {
        let parsed;
        try {
            parsed = new URL(urlStr);
        } catch (err) {
            reject(new Error('invalid_url'));
            return;
        }
        const transport = parsed.protocol === 'http:' ? http : https;
        const req = transport.request(
            {
                protocol: parsed.protocol,
                hostname: parsed.hostname,
                port: parsed.port || undefined,
                path: `${parsed.pathname}${parsed.search}`,
                method,
                timeout: timeoutMs,
                headers: { 'User-Agent': 'wrfcoin-collector-healthcheck/1.0' },
            },
            (res) => {
                // Drain response body so sockets close cleanly.
                res.resume();
                resolve({ status: res.statusCode || 0 });
            },
        );
        req.on('timeout', () => {
            req.destroy(new Error(`fetch_timeout_${timeoutMs}ms`));
        });
        req.on('error', reject);
        req.end();
    });
}

async function checkExternalFetch(options = {}) {
    const url = options.fetchUrl || process.env.COLLECTOR_HEALTH_FETCH_URL || DEFAULT_FETCH_URL;
    const timeoutMs = parsePositiveInt(
        options.fetchTimeoutMs ?? process.env.COLLECTOR_HEALTH_FETCH_TIMEOUT_MS,
        DEFAULT_FETCH_TIMEOUT_MS,
    );
    const requestFn = options.requestFn || defaultHttpRequest;
    try {
        let res = await withTimeout(
            Promise.resolve().then(() => requestFn(url, 'HEAD', timeoutMs)),
            timeoutMs + 500,
            'external_fetch',
        );
        if (res && res.status === 405) {
            res = await withTimeout(
                Promise.resolve().then(() => requestFn(url, 'GET', timeoutMs)),
                timeoutMs + 500,
                'external_fetch',
            );
        }
        const status = Number(res && res.status);
        if (!Number.isFinite(status) || status < 100 || status >= 500) {
            return { ok: false, status: Number.isFinite(status) ? status : 0, reason: 'upstream_unhealthy_status' };
        }
        return { ok: true, status };
    } catch (err) {
        return {
            ok: false,
            status: 0,
            reason: err && (err.code || err.message) ? String(err.code || err.message) : 'external_fetch_failed',
        };
    }
}

async function checkNodeHealth(options = {}) {
    if (options.skipNode || process.env.COLLECTOR_HEALTH_SKIP_NODE === '1') {
        return { ok: true, skipped: true };
    }
    const host = options.nodeHost || process.env.WRFCOIN_API_HOST || 'wrfcoin-node';
    const port = options.nodePort || process.env.WRFCOIN_API_PORT || '8556';
    const timeoutMs = parsePositiveInt(
        options.nodeTimeoutMs ?? process.env.COLLECTOR_HEALTH_NODE_TIMEOUT_MS,
        DEFAULT_NODE_TIMEOUT_MS,
    );
    const requestFn = options.nodeRequestFn || defaultHttpRequest;
    const url = `http://${host}:${port}/health`;
    try {
        const res = await withTimeout(
            Promise.resolve().then(() => requestFn(url, 'GET', timeoutMs)),
            timeoutMs + 500,
            'node_health',
        );
        const status = Number(res && res.status);
        if (status !== 200) {
            return { ok: false, status: Number.isFinite(status) ? status : 0, reason: 'node_unhealthy_status' };
        }
        return { ok: true, status };
    } catch (err) {
        return {
            ok: false,
            status: 0,
            reason: err && (err.code || err.message) ? String(err.code || err.message) : 'node_unreachable',
        };
    }
}

function newestWatermarkMtimeMs(dirs) {
    let newest = null;
    for (const dir of dirs) {
        if (!dir) continue;
        let names;
        try {
            names = fs.readdirSync(dir);
        } catch (_) {
            continue;
        }
        for (const name of names) {
            if (!name.startsWith('last-submitted-ts') || !name.endsWith('.txt')) continue;
            try {
                const st = fs.statSync(path.join(dir, name));
                if (st.isFile() && st.size > 0 && Number.isFinite(st.mtimeMs)) {
                    if (newest === null || st.mtimeMs > newest) newest = st.mtimeMs;
                }
            } catch (_) {
                /* ignore disappearing file */
            }
        }
    }
    return newest;
}

function checkLastCommitAge(options = {}) {
    const nowMs = Number.isFinite(options.nowMs) ? options.nowMs : Date.now();
    const maxAgeSecs = parsePositiveInt(
        options.maxCommitAgeSecs ?? process.env.COLLECTOR_HEALTH_MAX_COMMIT_AGE_SECS,
        DEFAULT_MAX_COMMIT_AGE_SECS,
    );
    const maxAgeMs = maxAgeSecs * 1000;
    const healthPath = getCollectorHealthPath(options);
    const health = loadCollectorHealth({ ...options, healthFilePath: healthPath });

    let lastCommitMs = null;
    let source = null;

    if (Number.isFinite(health.last_commit_ok_at_ms) && health.last_commit_ok_at_ms > 0) {
        lastCommitMs = health.last_commit_ok_at_ms;
        source = 'collector-health.json';
    } else {
        const fallbackDirs = options.watermarkDirs || [
            path.dirname(healthPath),
            path.dirname(getPendingRevealsPath(options)),
            '/app/data',
        ];
        const mtime = newestWatermarkMtimeMs([...new Set(fallbackDirs)]);
        if (mtime !== null) {
            lastCommitMs = mtime;
            source = 'watermark-mtime';
        }
    }

    if (lastCommitMs === null) {
        return {
            ok: false,
            source: 'none',
            age_secs: null,
            max_age_secs: maxAgeSecs,
            reason: 'no_recorded_commit',
        };
    }

    const ageMs = Math.max(0, nowMs - lastCommitMs);
    const ageSecs = Math.round(ageMs / 1000);
    if (ageMs > maxAgeMs) {
        return {
            ok: false,
            source,
            age_secs: ageSecs,
            max_age_secs: maxAgeSecs,
            reason: 'last_commit_stale',
        };
    }

    return {
        ok: true,
        source,
        age_secs: ageSecs,
        max_age_secs: maxAgeSecs,
    };
}

async function runHealthCheck(options = {}) {
    const [dnsCheck, externalFetchCheck, nodeCheck] = await Promise.all([
        checkExternalDns(options),
        checkExternalFetch(options),
        checkNodeHealth(options),
    ]);
    const commitAgeCheck = checkLastCommitAge(options);
    const ok = Boolean(dnsCheck.ok && externalFetchCheck.ok && nodeCheck.ok && commitAgeCheck.ok);
    return {
        ok,
        checks: {
            dns: dnsCheck,
            external_fetch: externalFetchCheck,
            node_health: nodeCheck,
            last_commit_age: commitAgeCheck,
        },
    };
}

module.exports = {
    DEFAULT_DNS_HOST,
    DEFAULT_FETCH_URL,
    DEFAULT_MAX_COMMIT_AGE_SECS,
    checkExternalDns,
    checkExternalFetch,
    checkNodeHealth,
    checkLastCommitAge,
    newestWatermarkMtimeMs,
    runHealthCheck,
};

if (require.main === module) {
    runHealthCheck()
        .then((report) => {
            const line = JSON.stringify(report);
            if (report.ok) {
                console.log(line);
                process.exit(0);
            } else {
                console.error(line);
                process.exit(1);
            }
        })
        .catch((err) => {
            console.error(JSON.stringify({ ok: false, error: err && err.message ? err.message : String(err) }));
            process.exit(1);
        });
}
