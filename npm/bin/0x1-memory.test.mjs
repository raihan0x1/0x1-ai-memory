import test from 'node:test';
import assert from 'node:assert/strict';

process.env.OX1_MEMORY_NPM_TEST = '1';
const { compareSemver, parseChecksum, shouldReuseInstalledBinary } = await import('./0x1-memory.mjs');

test('compareSemver compares major/minor/patch and prereleases accurately', () => {
  assert.equal(compareSemver('0.4.5', '0.4.4'), 1);
  assert.equal(compareSemver('v0.4.4', '0.4.4'), 0);
  assert.equal(compareSemver('0.4.3', '0.4.4'), -1);
  assert.equal(compareSemver('1.0.0', '0.9.9'), 1);
  assert.equal(compareSemver('0.4.5-rc.1', '0.4.5'), -1);
  assert.equal(compareSemver('invalid', '0.4.4'), null);
});

test('shouldReuseInstalledBinary avoids downgrades and honors OX1_MEMORY_VERSION', () => {
  assert.equal(shouldReuseInstalledBinary('0.4.5', '0.4.4', undefined), true);
  assert.equal(shouldReuseInstalledBinary('0.4.4', '0.4.4', ''), true);
  assert.equal(shouldReuseInstalledBinary('0.4.3', '0.4.4', undefined), false);
  assert.equal(shouldReuseInstalledBinary('0.4.5', '0.4.3', '0.4.3'), false);
  assert.equal(shouldReuseInstalledBinary('0.4.3', '0.4.3', '0.4.3'), true);
});

test('parseChecksum matches SHA256SUMS lines cleanly', () => {
  const sum = 'a'.repeat(64);
  const sumsText = [
    `${'b'.repeat(64)}  0x1-memory-linux-x64.tar.gz`,
    `${sum.toUpperCase()} *0x1-memory-darwin-arm64.tar.gz`,
  ].join('\n');
  assert.equal(parseChecksum(sumsText, '0x1-memory-darwin-arm64.tar.gz'), sum);
  assert.equal(parseChecksum(sumsText, '0x1-memory-windows-x64.zip'), null);
});
