// Every file or folder that a root package.json script names must be in the repository. Nothing is run.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, join, normalize } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('..', import.meta.url));
const { scripts } = JSON.parse(
  readFileSync(join(root, 'package.json'), 'utf8')
);

const inRepository = new Set(['.']);
for (const file of execFileSync('git', ['ls-files', '-z'], {
  cwd: root,
  encoding: 'utf8',
  maxBuffer: 1 << 28,
}).split('\0')) {
  for (let path = file; path && !inRepository.has(path); path = dirname(path))
    inRepository.add(path);
}

const NOT_READING = new Set(['echo', 'rm', 'open', 'curl', 'pkill', 'npm']);

/** The repository paths one command reads: the folders it enters, and arguments that look like a file or folder. */
export function namedPaths(command) {
  const paths = [];
  let folder = '.';
  for (const part of command.split(/\s*(?:&&|\|\||;|\|)\s*/)) {
    const words = part.match(/"[^"]*"|'[^']*'|\S+/g) ?? [];
    while (/^[A-Z_][A-Z0-9_]*=/.test(words[0] ?? '')) words.shift();
    if (words[0] === 'cd')
      paths.push(
        (folder = normalize(join(folder, words[1])).replace(/\/$/, ''))
      );
    if (words[0] === 'cd' || NOT_READING.has(words[0])) continue;
    words.forEach((word, i) => {
      const value = word.replace(/^--[\w-]+=/, '').replace(/^\*\*\//, '');
      const written =
        /^\d?>/.test(value) ||
        /^\d?>/.test(words[i - 1] ?? '') ||
        words[i - 1] === '--output-dir';
      const looksLikePath =
        /\.([cm]?[jt]s|sh|ya?ml|json|py)$/.test(value) || value.includes('/');
      if (
        written ||
        !looksLikePath ||
        /["'*:@={}$>]|^-|^\/|^reports\//.test(value)
      )
        return;
      paths.push(normalize(join(folder, value)).replace(/\/$/, ''));
    });
  }
  return paths;
}

function nearestType(path) {
  let folder = dirname(path);
  while (folder !== '.' && !inRepository.has(join(folder, 'package.json')))
    folder = dirname(folder);
  return JSON.parse(readFileSync(join(root, folder, 'package.json'), 'utf8'))
    .type;
}

const usesCommonJs = path => {
  const text = readFileSync(join(root, path), 'utf8');
  return (
    /^(?!\s*(\/\/|\*)).*(\brequire\(|\bmodule\.exports\b)/m.test(text) &&
    !text.includes('createRequire')
  );
};

test('reads the paths out of a command', () => {
  assert.deepEqual(namedPaths('cd tests && npx artillery run load/a.yml'), [
    'tests',
    'tests/load/a.yml',
  ]);
  assert.deepEqual(
    namedPaths('A=1 node scripts/a.js --x > logs/a.log 2>&1 &'),
    ['scripts/a.js']
  );
  assert.deepEqual(
    namedPaths('jest --config tests/j.cjs --testMatch=**/tests/a.js'),
    ['tests/j.cjs', 'tests/a.js']
  );
  assert.deepEqual(
    namedPaths(
      "echo 'moved to wrfcoin/backend repo' || curl http://localhost/x"
    ),
    []
  );
  assert.deepEqual(namedPaths('./scripts/a.sh && node b.js'), [
    'scripts/a.sh',
    'b.js',
  ]);
});

test('every script names files that are in the repository', () => {
  const missing = new Map();
  for (const [name, command] of Object.entries(scripts)) {
    for (const path of namedPaths(command)) {
      if (!inRepository.has(path))
        missing.set(path, [...(missing.get(path) ?? []), name]);
    }
  }
  assert.deepEqual(
    [...missing].map(([path, names]) => `${path} (${names.join(', ')})`),
    [],
    'scripts that cannot work'
  );
});

test('every script that another one runs exists', () => {
  const missing = Object.entries(scripts).flatMap(([name, command]) =>
    [...command.matchAll(/npm run ([\w:.-]+)/g)]
      .filter(([, called]) => !scripts[called])
      .map(([, called]) => `${called} (${name})`)
  );
  assert.deepEqual(missing, []);
});

test('node can load the files it is given', () => {
  // "type": "module" makes Node refuse require() and module.exports in a .js file; those are .cjs.
  const refused = Object.entries(scripts).flatMap(([name, command]) => {
    const loaded = /\bnode /.test(command)
      ? namedPaths(command)
      : [...command.matchAll(/--(?:config|options)[= ](\S+)/g)].map(
          match => match[1]
        );
    return loaded
      .filter(
        path =>
          path.endsWith('.js') &&
          nearestType(path) === 'module' &&
          usesCommonJs(path)
      )
      .map(path => `${path} (${name})`);
  });
  assert.deepEqual(refused, []);
});
