// A node that answers with what the real handlers answered
// (contract-fixtures/launch-api-responses.json) and checks transfers the way the node
// does, with Node's own crypto rather than the kit's.
import { createPublicKey, verify } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createServer } from 'node:http';

export const fixture = (name) =>
  JSON.parse(readFileSync(new URL(`../../../contract-fixtures/${name}`, import.meta.url), 'utf8'));

const { responses } = fixture('launch-api-responses.json');
export const captured = (name) => structuredClone(responses.find((r) => r.name === name));

const RANK = { public: 0, reader: 1, contributor: 2 };
export const TOKENS = { reader: 'mock-reader', contributor: 'mock-contributor' };

function verifies({ from, to, amount, nonce, auth_pubkey, auth_signature }) {
  const integer = (value, bytes) => {
    const out = Buffer.alloc(8);
    out.writeBigUInt64LE(BigInt(value));
    return out.subarray(0, bytes);
  };
  const text = (value) => [integer(Buffer.byteLength(value), 4), Buffer.from(value)];
  const message = Buffer.concat([
    Buffer.from('wrfcoin_transparent_transfer_auth_v2'),
    ...['777', 'testnet', from, to].flatMap(text),
    integer(amount, 8),
    integer(nonce, 8),
  ]);
  const key = createPublicKey({
    key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), Buffer.from(auth_pubkey, 'hex')]),
    format: 'der',
    type: 'spki',
  });
  return verify(null, message, key, Buffer.from(auth_signature, 'hex'));
}

/** `override(request)` may return `{status, body}` (or `'drop'`) to replace an answer. */
export async function startMockNode(override = () => undefined) {
  const requests = [];
  const server = createServer(async (req, res) => {
    let raw = '';
    for await (const chunk of req) raw += chunk;
    const body = raw ? JSON.parse(raw) : undefined;
    const token = req.headers.authorization?.replace('Bearer ', '');
    requests.push({ method: req.method, url: req.url, token, body });
    const send = (status, json) => {
      res.writeHead(status, { 'content-type': 'application/json' });
      res.end(typeof json === 'string' ? json : JSON.stringify(json));
    };
    const special = override({ method: req.method, url: req.url, body });
    if (special === 'drop') return req.socket.destroy();
    if (special) return send(special.status, special.body);

    const path = (uri) => uri.split('?')[0];
    // Answers captured with another role (an operator sees more) are not what a kit user gets.
    const match = responses.find(
      (r) => r.role in RANK && r.method === req.method && path(r.uri) === path(req.url),
    );
    if (!match) return send(404, captured('block not found').body);
    const error = (status, code) => send(status, { ok: false, data: null, error: { code, message: code } });
    if (match.role !== 'public' && !token) return error(401, 'UNAUTHORIZED');
    const rank = token === TOKENS.contributor ? 2 : token === TOKENS.reader ? 1 : 0;
    if (rank < RANK[match.role]) return error(403, 'FORBIDDEN');
    if (req.method !== 'POST') return send(match.status, match.body);
    const answer = captured(verifies(body) && body.transparent_opt_out ? 'transfer' : 'transfer refused');
    return send(answer.status, answer.body);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return {
    requests,
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    close: () => new Promise((resolve) => server.close(resolve).closeAllConnections()),
  };
}
