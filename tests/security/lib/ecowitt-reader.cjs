'use strict';

const { normalizeMetricReading, normalizePressure } = require('../ambient-weather-comparison.cjs');
const { stationMetadata } = require('./ambient-pipeline.cjs');
const { normalizeMac, verifyObservationFreshness } = require('./ambient-roster-verifier.cjs');

const REAL_TIME_URL = 'https://api.ecowitt.net/api/v3/device/real_time';
const WEATHER_FIELDS = [
    'outdoor.temperature', 'outdoor.humidity', 'outdoor.dew_point', 'pressure.relative', 'pressure.absolute',
    'wind.wind_speed', 'wind.wind_direction', 'wind.wind_gust', 'rainfall.hourly', 'rainfall_piezo.hourly',
    'solar_and_uvi.uvi', 'solar_and_uvi.solar',
].join(',');
const MAX_RESPONSE_BYTES = 64 * 1024;
const REQUEST_TIMEOUT_MS = 8000;
// Ecowitt allows 1 call/sec per API key and 3/sec per application key.
// Pace the entire reader to cover stations sharing either key.
const MIN_REQUEST_INTERVAL_MS = 1100;
const INITIAL_BACKOFF_MS = 60_000;
const MAX_BACKOFF_MS = 30 * 60_000;
const MAX_FIELD_SKEW_MS = 5 * 60_000;

const identity = (value) => value;
const TEMPERATURE = { '°c': identity, '°f': (value) => (value - 32) * 5 / 9 };
const PRESSURE = { hpa: identity, inhg: (value) => value * 33.8639, mmhg: (value) => value * (1013.25 / 760) };
const WIND = { 'm/s': identity, mph: (value) => value * 0.44704 };
const RAIN = { mm: identity, in: (value) => value * 25.4 };
const PERCENT = { '%': identity };
const DIRECTION = { '°': identity, 'º': identity };
const UVI = { index: identity, uvi: identity, '': identity };
const SOLAR = { 'w/m²': identity, 'w/m2': identity, 'w/m^2': identity };

function numeric(value) {
    if (typeof value === 'string' && value.trim() !== '') value = Number(value);
    return Number.isFinite(value) ? value : null;
}

function sample(field, conversions) {
    const value = numeric(field?.value);
    const seconds = numeric(field?.time);
    if (value === null || !Number.isSafeInteger(seconds) || seconds <= 0) return null;
    if (typeof field.unit !== 'string') return null;
    const unit = field.unit.trim().toLowerCase().replace('℃', '°c').replace('℉', '°f');
    if (!Object.hasOwn(conversions, unit)) return null;
    const metric = conversions[unit](value);
    if (!Number.isFinite(metric)) return null;
    return { ms: seconds * 1000, value: Number(metric.toFixed(1)) };
}

function normalizeObservation(data, meta, nowMs, maxAgeMinutes) {
    const temperature = sample(data?.outdoor?.temperature, TEMPERATURE);
    const humidity = sample(data?.outdoor?.humidity, PERCENT);
    const relative = sample(data?.pressure?.relative, PRESSURE);
    const absolute = sample(data?.pressure?.absolute, PRESSURE);
    const wind = sample(data?.wind?.wind_speed, WIND);
    // The envelope time is the request time. Use a measured weather field
    // as the observation timestamp, even when ancillary sensors report later.
    const timestamp = Math.max(0, ...[temperature, humidity, relative, absolute, wind]
        .filter((field) => field && field.ms <= nowMs)
        .map((field) => field.ms));
    if (!timestamp) return null;

    const value = (field) => {
        if (!field || field.ms > nowMs || Math.abs(timestamp - field.ms) > MAX_FIELD_SKEW_MS) return null;
        return verifyObservationFreshness({ recorded_at: new Date(field.ms).toISOString() }, { nowMs, maxAgeMinutes }).ok
            ? field.value : null;
    };
    const recordedAt = new Date(timestamp).toISOString();
    const freshness = verifyObservationFreshness({ recorded_at: recordedAt }, { nowMs, maxAgeMinutes });
    if (!freshness.ok) return { normalized: [], stale: true };

    const pressure = normalizePressure(value(relative), value(absolute), meta, 'ecowitt');
    const reading = normalizeMetricReading({
        temperature_c: value(temperature),
        humidity_pct: value(humidity),
        wind_speed_ms: value(wind),
        wind_direction_deg: value(sample(data.wind?.wind_direction, DIRECTION)),
        wind_gust_ms: value(sample(data.wind?.wind_gust, WIND)),
        precipitation_mm: value(sample(data.rainfall?.hourly, RAIN))
            ?? value(sample(data.rainfall_piezo?.hourly, RAIN)),
        dew_point_c: value(sample(data.outdoor?.dew_point, TEMPERATURE)),
        uv_index: value(sample(data.solar_and_uvi?.uvi, UVI)),
        solar_radiation_wm2: value(sample(data.solar_and_uvi?.solar, SOLAR)),
        recorded_at: recordedAt,
    }, pressure, meta, 'ecowitt');
    return { normalized: [reading], stale: false };
}

function retryAfterMs(response, nowMs) {
    const header = response.headers?.get('retry-after');
    if (!header) return 0;
    const seconds = numeric(header);
    if (seconds !== null) return Math.max(0, seconds * 1000);
    return Math.max(0, Date.parse(header) - nowMs) || 0;
}

async function readResponseJson(response, signal) {
    if (!response.body) throw new Error('Ecowitt response has no body');
    if (Number(response.headers.get('content-length')) > MAX_RESPONSE_BYTES) {
        void response.body.cancel().catch(() => {});
        throw new Error('Ecowitt response too large');
    }

    const reader = response.body.getReader();
    let bytes = 0;
    const chunks = [];
    try {
        while (true) {
            signal.throwIfAborted();
            const { done, value } = await reader.read();
            if (done) break;
            bytes += value.byteLength;
            if (bytes > MAX_RESPONSE_BYTES) throw new Error('Ecowitt response too large');
            chunks.push(value);
        }
        signal.throwIfAborted();
        return JSON.parse(Buffer.concat(chunks, bytes).toString('utf8'));
    } catch (error) {
        void reader.cancel().catch(() => {});
        throw error;
    } finally {
        reader.releaseLock();
    }
}

function createEcowittReader({
    fetchFn = (...args) => fetch(...args),
    now = Date.now,
    sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
} = {}) {
    let nextRequestAt = 0;
    let throttleUntil = 0;
    const failures = new Map();

    return async function fetchEcowittReadings(station, opts = {}) {
        const mac = normalizeMac(station.mac);
        if (!mac || !(station.model || station.device_model) || !station.apiKey || !station.appKey) {
            return { ok: false, reason: 'invalid_config', detail: 'Ecowitt station is missing its device binding or credentials' };
        }

        const previous = failures.get(mac);
        const backingOff = { ok: false, reason: 'history', detail: 'Ecowitt request deferred during backoff' };
        if (now() < Math.max(throttleUntil, previous?.until ?? 0)) return backingOff;
        const requestAt = Math.max(now(), nextRequestAt);
        nextRequestAt = requestAt + MIN_REQUEST_INTERVAL_MS;
        const wait = requestAt - now();
        if (wait > 0) await sleep(wait);
        if (now() < Math.max(throttleUntil, failures.get(mac)?.until ?? 0)) return backingOff;

        const fail = (detail, { throttled = false, retryAfter = 0 } = {}) => {
            const delay = Math.min(MAX_BACKOFF_MS, (previous?.delay ?? INITIAL_BACKOFF_MS / 2) * 2);
            const until = now() + Math.max(delay, retryAfter);
            failures.set(mac, { delay, until });
            if (throttled) throttleUntil = Math.max(throttleUntil, until);
            return { ok: false, reason: 'history', detail };
        };

        const url = new URL(REAL_TIME_URL);
        url.search = new URLSearchParams({
            application_key: station.appKey,
            api_key: station.apiKey,
            mac,
            call_back: WEATHER_FIELDS,
            temp_unitid: '1',
            pressure_unitid: '3',
            wind_speed_unitid: '6',
            rainfall_unitid: '12',
            solar_irradiance_unitid: '16',
        });
        let payload;
        let retryAfter;
        try {
            // Real-time is a single snapshot. Never follow redirects or response-provided links.
            const signal = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
            const response = await fetchFn(url, { redirect: 'error', signal });
            retryAfter = retryAfterMs(response, now());
            if (!response.ok) {
                void response.body?.cancel().catch(() => {});
                return fail('Ecowitt HTTP request failed', { throttled: response.status === 429, retryAfter });
            }
            payload = await readResponseJson(response, signal);
        } catch (_) {
            // Transport errors and response bodies may contain the credential-bearing URL.
            return fail('Ecowitt request or response failed');
        }

        if (payload?.code !== 0 && payload?.code !== '0') {
            const throttled = [-1, '-1', 45001, '45001'].includes(payload?.code);
            return fail('Ecowitt API declined the request', { throttled, retryAfter });
        }
        failures.delete(mac);

        const stationMeta = await stationMetadata(station, opts.lookupRegisteredElevation);
        stationMeta.source_id = station.stationId;
        stationMeta.model_binding = 'operator_asserted';
        const observation = normalizeObservation(payload.data, stationMeta, now(), opts.maxAgeMinutes);
        return {
            ok: true,
            normalized: observation?.normalized ?? [],
            stale: observation?.stale ?? false,
            rawCount: observation ? 1 : 0,
            stationMeta,
            stationName: station.stationId,
            modelBinding: stationMeta.model_binding,
        };
    };
}

module.exports = { createEcowittReader };
