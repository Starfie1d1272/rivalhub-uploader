// Development-only: run the real pinned receiver validator, not a second schema.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire, registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [rivalHub, resultPath, dependencyRoot = rivalHub] = process.argv.slice(2);
assert(rivalHub && resultPath, 'Usage: node scripts/validate-v1.mjs <RivalHub checkout> <evidence command result.json> [Zod installation prefix]');

const revision = '03ee79f738c54727d853a5adeefb7c6cec98b606';
const schemaDigest = 'd10e8c59c2ea459a434d5b86631c93ce9487da3c03100d1cefe4f4d9ff112624';
const sha = (bytes) => createHash('sha256').update(bytes).digest('hex');
const root = resolve(rivalHub);
const manifest = pathToFileURL(join(resolve(dependencyRoot), 'package.json')).href;
const fromRivalHub = createRequire(manifest);
assert.equal(fromRivalHub('zod/package.json').version, '4.6.7', 'Use the pinned RivalHub Zod installation');
const source = (path) => execFileSync('git', ['-C', root, 'show', revision + ':' + path]);
assert.equal(sha(source('docs/contracts/rivalhub-demo-evidence-v1.schema.json')), schemaDigest);

const temp = mkdtempSync(join(tmpdir(), 'rivalhub-validator-'));
try {
  writeFileSync(join(temp, 'package.json'), '{"type":"module"}');
  for (const file of ['contract', 'diagnostics', 'diagnostic-safety', 'validation-error']) {
    writeFileSync(join(temp, file + '.ts'), source('src/lib/demo-evidence/' + file + '.ts'));
  }
  const tempUrl = pathToFileURL(temp + '/').href;
  const hook = registerHooks({
    resolve(specifier, context, nextResolve) {
      if (!context.parentURL?.startsWith(tempUrl)) return nextResolve(specifier, context);
      if (specifier === 'zod') return nextResolve(specifier, { ...context, parentURL: manifest });
      if (specifier.startsWith('./') && !specifier.endsWith('.ts')) {
        const typed = new URL(specifier + '.ts', context.parentURL);
        if (existsSync(typed)) return nextResolve(typed.href, context);
      }
      return nextResolve(specifier, context);
    },
  });
  try {
    const { parseRivalHubDemoEvidenceV1 } = await import(pathToFileURL(join(temp, 'contract.ts')).href);
    const result = JSON.parse(readFileSync(resultPath, 'utf8'));
    const identity = parseRivalHubDemoEvidenceV1(result.payload);
    const encode = (value) => {
      if (value === null || typeof value !== 'object') return JSON.stringify(value);
      if (Array.isArray(value)) return '[' + value.map(encode).join(',') + ']';
      return '{' + Object.keys(value).sort().map((key) =>
        JSON.stringify(key) + ':' + encode(value[key])).join(',') + '}';
    };
    assert.equal(sha(encode(result.payload)), result.requestDigest);
    assert.equal(result.idempotencyKey, 'dak:' + identity.target.matchMapId + ':' + result.requestDigest);
    console.log(JSON.stringify({ checked: revision, rounds: identity.sourceFacts.rounds.length,
      participants: identity.participants.length, requestDigest: result.requestDigest }));
  } finally {
    hook.deregister();
  }
} finally {
  rmSync(temp, { recursive: true, force: true });
}
