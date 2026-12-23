import assert from 'node:assert/strict';
import test from 'node:test';
import { checkTree, findUnpublished } from './check-package-commands.mjs';

const names = (text, published) => findUnpublished(text, published).map(({ name }) => name);

test('this repository names no unpublished package in an install command', () => {
  assert.deepEqual(checkTree(new URL('..', import.meta.url).pathname), []);
});

test('finds every kind of command', () => {
  for (const [text, name] of [
    ['npm install @wrfcoin/demo', '@wrfcoin/demo'],
    ['npm i -g wrfcoin-demo@latest', 'wrfcoin-demo@latest'],
    ["  installCommand: 'yarn add axios @wrfcoin/demo',", '@wrfcoin/demo'],
    ['`npx wrfcoin-demo install --mainnet`', 'wrfcoin-demo'],
    ['pip install "wrfcoin-demo[cli]"', 'wrfcoin-demo[cli]'],
    ['conda install -c conda-forge wrfcoin-demo', 'wrfcoin-demo'],
    ['cargo install wrfcoin-demo', 'wrfcoin-demo'],
    ['go get github.com/wrfcoin/demo@latest', 'github.com/wrfcoin/demo@latest'],
    ['composer require wrfcoin/demo', 'wrfcoin/demo'],
    ['dotnet add package WRFCoin.Demo', 'WRFCoin.Demo'],
    ["pod 'WRFCoinDemo', '~> 1.0'", 'WRFCoinDemo'],
    ['implementation("com.wrfcoin:demo:1.0.0")', 'com.wrfcoin:demo:1.0.0'],
    ['<groupId>org.wrfcoin</groupId>', 'org.wrfcoin'],
    ['https://unpkg.com/@wrfcoin/demo@latest/x.js', '@wrfcoin/demo'],
    ['sudo apt install -y wrfcoin-demo', 'wrfcoin-demo'],
    ['curl -sSL https://get.wrfcoin.example/setup.sh | sudo bash', 'get.wrfcoin.example'],
    ['docker pull wrfcoin/node:latest', 'wrfcoin/node:latest'],
    ['docker run -d --name wrfcoin-node \\\n  -p 1:1 \\\n  wrfcoin/node:latest', 'wrfcoin/node:latest'],
  ]) {
    assert.deepEqual(names(text), [name], text);
  }
});

test('leaves other commands alone', () => {
  for (const text of [
    'npx hardhat verify --network wrfcoin_testnet ADDRESS',
    'docker exec wrfcoin-devcontainer npm install --silent',
    'npm install /path/to/wrfcoin-generated-types-0.1.0.tgz',
    'cargo install --path tools/cli/WrfcoinCLI wrfcoin_cli',
    'docker run --rm --name wrfcoin-db postgres:16',
    'export WRFCOIN_P2P_HOST=0.0.0.0',
    'curl -s https://example.com/wrfcoin.json | jq .',
    'npm install axios && cd wrfcoin-app',
    'git clone https://github.com/wrfcoin/core4.git',
  ]) {
    assert.deepEqual(names(text), [], text);
  }
});

test('a dependency line counts in a guide, not in a manifest', () => {
  for (const text of ['wrfcoin-demo = "0.1.0"', '  "@wrfcoin/demo": "^1.0.0",', 'wrfcoin-demo>=1.2', 'image: wrfcoin/demo:latest']) {
    assert.equal(findUnpublished(text, undefined, 'docs/guide.md').length, 1, text);
    assert.equal(findUnpublished(text, undefined, 'package.json').length, 0, text);
  }
});

test('a published name passes, and only that name', () => {
  const published = new Set(['@wrfcoin/demo']);
  assert.deepEqual(names('npm install @wrfcoin/demo @wrfcoin/other', published), ['@wrfcoin/other']);
});
