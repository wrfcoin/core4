'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const fs = require('node:fs');
const { writeStationDashboardFiles } = require('./fetch-ambient-weather-multi.cjs');

test('Ecowitt dashboard omits the device MAC without mutating the collector binding', t => {
    const mac = '02:00:00:00:00:01';
    const fetchResult = {
        stationMeta: { mac, device_model: 'test' },
        normalized: [{ source: 'ecowitt', temperature_c: 17 }],
    };
    const files = [];
    t.mock.method(fs, 'mkdirSync', () => {});
    t.mock.method(fs, 'writeFileSync', (_name, body) => files.push(body));
    writeStationDashboardFiles({ provider: 'ecowitt', stationId: 'fixture' }, fetchResult, null);
    assert.equal(files.length, 1);
    assert.equal(files[0].includes(mac), false);
    assert.equal(JSON.parse(files[0]).station.mac, null);
    assert.equal(JSON.parse(files[0]).normalized[0].temperature_c, 17);
    assert.equal(fetchResult.stationMeta.mac, mac);
});

test('Ambient dashboard retains its existing MAC field', t => {
    const mac = '02:00:00:00:00:02';
    const files = [];
    t.mock.method(fs, 'mkdirSync', () => {});
    t.mock.method(fs, 'writeFileSync', (_name, body) => files.push(body));
    writeStationDashboardFiles({ provider: 'ambient', stationId: 'fixture' }, {
        stationMeta: { mac }, normalized: [],
    }, null);
    assert.equal(files.length, 1);
    assert.equal(JSON.parse(files[0]).station.mac, mac);
});
