#!/usr/bin/env node
// Install commands may only name WRFCoin packages that are published.
//
// Reads every tracked text file and fails on a command that would fetch a WRFCoin
// package, container image or build coordinate that is not in PUBLISHED.
//
//   node scripts/check-package-commands.mjs [folder]
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/** Published names, exactly as a command writes them. Add one in the change that publishes it. */
export const PUBLISHED = new Set([]);

/** Images a `docker run` in this repository uses only after building them here. */
export const BUILT_HERE = new Set([]);

/** Files that keep old text on purpose: this check, lock files, a project's own coordinates, dated records. */
export const SKIP = [
  /(^|\/)check-package-commands(\.test)?\.mjs$/,
  /^docs\/(attached_assets|historical|analysis)\//,
  /^docs\/(gh-issues-priority-plan|api\/generated-code-inventory)\.md$/,
  /(^|\/)(package-lock\.json|pom\.xml|[^/]+\.lock)$/,
];

const OURS = /^(@wrfcoin\/[\w.-]+|wrfcoin[\w.-]*)(\[[\w,]*\])?((@|[=~<>^!]=?).*)?$/i;
const IMAGE = /^((docker\.io|ghcr\.io)\/)?wrfcoin\/[\w./-]+/i;
const COORDINATE = /^(com|org|io)\.wrfcoin[\w.]*:[\w.-]+/i;
const GO_MODULE = /^github\.com\/wrfcoin\/[\w./-]+/i;

// Every argument may be a package, or (first: true) only the first one is.
const COMMANDS = [
  { run: /\b(?:npm|pnpm|bun)\s+(?:i|install|add)\b/, name: OURS },
  { run: /\byarn\s+(?:global\s+)?add\b/, name: OURS },
  { run: /\b(?:npx|bunx|pnpm\s+dlx|yarn\s+dlx|npm\s+exec|npm\s+create|pipx\s+run|uvx)\b/, name: OURS, first: true },
  { run: /\b(?:pip3?|pipx|uv\s+pip|conda|mamba|brew|gem|apt|apt-get|dnf|yum)\s+install\b/, name: OURS },
  { run: /\b(?:poetry|uv|cargo)\s+add\b/, name: OURS },
  { run: /\bcargo\s+install\b/, name: OURS },
  { run: /\bcomposer\s+require\b/, name: IMAGE },
  { run: /\b(?:Install-Package|dotnet\s+add\s+(?:\S+\s+)?package)\b/, name: OURS, first: true },
  { run: /\bpod(?=\s+['"])/, name: OURS, first: true },
  { run: /\bgo\s+(?:get|install)\b/, name: GO_MODULE },
  { run: /\bdocker\s+pull\b/, name: IMAGE },
  { run: /\bdocker\s+run\b/, name: IMAGE, except: BUILT_HERE },
  { run: /\b(?:implementation|api|compile|classpath)(?=\s*[("'])/, name: COORDINATE, first: true },
];
const ANYWHERE = [
  /<groupId>\s*((?:com|org|io)\.wrfcoin[\w.]*)/i,
  /(?:unpkg\.com|jsdelivr\.net\/npm|esm\.sh)\/(@?wrfcoin[\w./-]*)/i,
  // A setup script piped into a shell. None is published.
  /\b(?:curl|wget)\b[^|]*?((?:[\w-]+\.)*wrfcoin\.\w+)[^|]*\|\s*(?:sudo\s+)?(?:ba|z)?sh\b/i,
];
// A dependency line shown in a guide: `wrfcoin-demo = "0.1.0"`, `"@wrfcoin/demo": "^1.0.0"`.
const GUIDE = /\.(md|mdx|html)$/;
const IMAGE_LINE = /^\s*image:\s*["']?(wrfcoin\/[\w.:/-]+)/;
const DEPENDENCY = /^\s*["']?(@wrfcoin\/[\w.-]+|wrfcoin[_-][\w.-]+)["']?\s*(?:[:=]|==|>=)\s*["']?[\^~]?\d+\.\d/;

/** The unpublished names `text` tells a reader to fetch: `[{ line, name }]`. */
export function findUnpublished(text, published = PUBLISHED, file = '') {
  const patterns = GUIDE.test(file) ? [...ANYWHERE, IMAGE_LINE, DEPENDENCY] : ANYWHERE;
  const found = [];
  const add = (line, name) => {
    if (!published.has(name)) found.push({ line, name });
  };
  const lines = text.split(/\r?\n/);
  for (let index = 0; index < lines.length; index++) {
    const line = index + 1;
    let command = lines[index];
    for (const pattern of patterns) {
      const match = pattern.exec(command);
      if (match) add(line, match[1]);
    }
    // A command may continue on the next line.
    while (/\\\s*$/.test(command) && index + 1 < lines.length) command = `${command.replace(/\\+\s*$/, ' ')}${lines[++index]}`;
    for (const { run, name, first, except } of COMMANDS) {
      for (const match of command.matchAll(new RegExp(run, 'g'))) {
        const rest = command.slice(match.index + match[0].length).split(/\s&&\s|\s\|\|?\s|;|\s#\s|\\n/)[0];
        if (/\s--(path|git)\b/.test(rest)) continue; // built from a checkout
        const words = rest
          .split(/[\s"'`()<]+/)
          .map((word) => word.replace(/[,.:*]+$/, ''))
          .filter((word) => word && !word.startsWith('-'));
        for (const word of first ? words.slice(0, 1) : words) if (name.test(word) && !except?.has(word)) add(line, word);
      }
    }
  }
  return found;
}

export function checkTree(root) {
  const files = execFileSync('git', ['-C', root, 'grep', '-I', '-l', '-i', 'wrfcoin'], { encoding: 'utf8', maxBuffer: 1 << 26 });
  return files
    .split('\n')
    .filter((file) => file && !SKIP.some((pattern) => pattern.test(file)))
    .flatMap((file) =>
      findUnpublished(readFileSync(join(root, file), 'utf8'), PUBLISHED, file).map(({ line, name }) => `${file}:${line}: ${name}`),
    );
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const root = resolve(process.argv[2] ?? join(fileURLToPath(import.meta.url), '../..'));
  const problems = checkTree(root);
  if (problems.length) {
    console.error(`${problems.length} install command(s) name a package that is not published:\n${problems.join('\n')}`);
    process.exit(1);
  }
  console.log('Package commands OK: every WRFCoin package named in an install command is published.');
}
