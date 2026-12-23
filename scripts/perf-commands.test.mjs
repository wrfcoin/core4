// The perf commands in package.json must name files that exist and can load. Nothing is run or requested.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import test from 'node:test';

const root = new URL('../', import.meta.url);
const { scripts, type } = JSON.parse(readFileSync(new URL('package.json', root), 'utf8'));
const load = createRequire(root);

for (const name of ['benchmark', 'iot', 'enterprise', 'quick', 'artillery']) {
  test(`perf:${name}`, () => {
    const command = scripts[`perf:${name}`];
    const file = command.match(/(?<![\w-])tests\/performance\/[\w.-]+/)?.[0];
    if (!file) {
      // No file: it must say so and fail, so nobody takes it for a result.
      assert.match(command, /^echo '.* is unavailable: .*' && exit 1$/);
      return;
    }
    assert.ok(existsSync(new URL(file, root)), `${file} does not exist`);
    if (!/\.[cm]?js$/.test(file)) return;
    const text = readFileSync(new URL(file, root), 'utf8');
    // Under "type": "module", node refuses require() in a .js file. Jest does not.
    const refused = command.startsWith('node ') && type === 'module' && file.endsWith('.js') && /\brequire\(/.test(text);
    assert.ok(!refused, `${file} uses require(), which node refuses in a .js file here`);
    for (const [, near] of text.matchAll(/require\('(\.[^']+)'\)/g)) {
      assert.doesNotThrow(() => load.resolve(new URL(near, new URL(file, root)).pathname), `${file} needs ${near}`);
    }
  });
}
