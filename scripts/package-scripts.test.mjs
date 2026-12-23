// Every file or folder that a root package.json script names must be in the repository. Nothing is run.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, join, normalize } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const { scripts } = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));

// Named by a script but not here, and still to be decided. Only ever remove lines.
const KNOWN_MISSING = [
  'blockchain-core',
  'fuzz-testing',
  'fuzz-testing/security-tools',
  'scripts/build-mkdocs.sh',
  'scripts/canary-health-monitor.js',
  'scripts/ci-cd-quality-gate.js',
  'scripts/dev-setup.js',
  'scripts/environment-switcher.js',
  'scripts/generate-docs.js',
  'scripts/generate-graphql-docs.js',
  'scripts/manual-validation/chaos-test-runner.js',
  'scripts/quality-alerting-system.js',
  'scripts/quality-dashboard-server.js',
  'scripts/quality-metrics-reporter.js',
  'scripts/seed-test-data.js',
  'scripts/start-quality-monitoring.sh',
  'scripts/stop-quality-monitoring.sh',
  'scripts/test-security-workflows.js',
  'scripts/test-setup.js',
  'scripts/todo-fixme-scanner.js',
  'scripts/turbo-cache-monitor.js',
  'scripts/validate-docs-style.js',
  'scripts/validate-security-gatekeeping.js',
  'scripts/validate-turbo-setup.js',
  'scripts/wrf-db-tool.js',
  'sdk/js',
  'sdk/python',
  'test/run-multisig-security-tests.cjs',
  'test/validate-multisig-setup.cjs',
  'tests/e2e/workflows/carbon-credits',
  'tests/e2e/workflows/computational-jobs',
  'tests/e2e/workflows/cross-chain-bridge',
  'tests/e2e/workflows/defi',
  'tests/e2e/workflows/governance',
  'tests/e2e/workflows/nft-marketplace',
  'tests/e2e/workflows/user-onboarding',
  'tests/e2e/workflows/weather-data',
];

const inRepository = new Set(['.']);
for (const file of execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8', maxBuffer: 1 << 28 }).split('\0')) {
  for (let path = file; path && !inRepository.has(path); path = dirname(path)) inRepository.add(path);
}

const NOT_READING = new Set(['echo', 'rm', 'open', 'curl', 'pkill', 'npm']);

/** The repository paths one command reads: the folders it enters, and arguments that look like a file or folder. */
export function namedPaths(command) {
  const paths = [];
  let folder = '.';
  for (const part of command.split(/\s*(?:&&|\|\||;|\|)\s*/)) {
    const words = part.match(/"[^"]*"|'[^']*'|\S+/g) ?? [];
    while (/^[A-Z_][A-Z0-9_]*=/.test(words[0] ?? '')) words.shift();
    if (words[0] === 'cd') paths.push((folder = normalize(join(folder, words[1])).replace(/\/$/, '')));
    if (words[0] === 'cd' || NOT_READING.has(words[0])) continue;
    words.forEach((word, i) => {
      const value = word.replace(/^--[\w-]+=/, '').replace(/^\*\*\//, '');
      const written = /^\d?>/.test(value) || /^\d?>/.test(words[i - 1] ?? '') || words[i - 1] === '--output-dir';
      const looksLikePath = /\.([cm]?[jt]s|sh|ya?ml|json|py)$/.test(value) || value.includes('/');
      if (written || !looksLikePath || /["'*:@={}$>]|^-|^\/|^reports\//.test(value)) return;
      paths.push(normalize(join(folder, value)).replace(/\/$/, ''));
    });
  }
  return paths;
}

test('reads the paths out of a command', () => {
  assert.deepEqual(namedPaths('cd tests && npx artillery run load/a.yml'), ['tests', 'tests/load/a.yml']);
  assert.deepEqual(namedPaths('A=1 node scripts/a.js --x > logs/a.log 2>&1 &'), ['scripts/a.js']);
  assert.deepEqual(namedPaths('jest --config tests/j.cjs --testMatch=**/tests/a.js'), ['tests/j.cjs', 'tests/a.js']);
  assert.deepEqual(namedPaths("echo 'moved to wrfcoin/backend repo' || curl http://localhost/x"), []);
  assert.deepEqual(namedPaths('./scripts/a.sh && node b.js'), ['scripts/a.sh', 'b.js']);
});

test('every script names files that are in the repository', () => {
  const missing = new Map();
  for (const [name, command] of Object.entries(scripts)) {
    for (const path of namedPaths(command)) {
      if (!inRepository.has(path)) missing.set(path, [...(missing.get(path) ?? []), name]);
    }
  }
  const news = [...missing].filter(([path]) => !KNOWN_MISSING.includes(path)).map(([path, names]) => `${path} (${names.join(', ')})`);
  assert.deepEqual(news, [], 'scripts that cannot work');
  assert.deepEqual(KNOWN_MISSING.filter(path => !missing.has(path)), [], 'remove these from KNOWN_MISSING');
});

test('the performance benchmarks can load', () => {
  // "type": "module" makes Node refuse require() in a .js file, so that one is .cjs; Jest runs the other.
  assert.match(scripts['perf:benchmark'], /^node \S+\.cjs$/);
  assert.match(scripts['perf:enterprise'], /^jest /);
});
