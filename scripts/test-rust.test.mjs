import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const WRAPPER = fileURLToPath(new URL('./test-rust.mjs', import.meta.url));
const MAC_ONLY = { skip: process.platform !== 'darwin' };

function fixture(t) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'dev-dock-runner-test-')));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const cwd = join(root, 'test crate');
  const temp = join(root, 'test temp');
  const original = join(cwd, 'original-test');
  mkdirSync(cwd);
  mkdirSync(temp);
  writeFileSync(
    join(root, 'cargo'),
    `#!/usr/bin/env node
const { spawnSync } = require('node:child_process');
const args = process.argv.slice(2);
const runnerIndex = args.findIndex(arg => arg.startsWith('target."cfg(') && arg.includes('.runner='));
if (runnerIndex < 0) {
  process.stdout.write(JSON.stringify({ args, cwd: process.cwd() }) + '\\n');
  process.exit(23);
}
const runnerConfig = args[runnerIndex];
const runner = JSON.parse(runnerConfig.split('.runner=')[1]);
args.splice(runnerIndex - 1, 2);
process.stdout.write(JSON.stringify({ args, cwd: process.cwd(), runnerConfig }) + '\\n');
const testArgs = args.slice(args.indexOf('--') + 1);
const run = spawnSync(runner[0], [...runner.slice(1), process.env.TEST_BINARY, ...testArgs], {
  stdio: 'inherit',
});
if (run.error) throw run.error;
if (run.signal) process.kill(process.pid, run.signal);
process.exit(run.status);
`,
    { mode: 0o700 },
  );
  writeFileSync(
    original,
    `#!/usr/bin/env node
const fs = require('node:fs');
const path = require('node:path');
const executable = process.argv[1];
const directory = path.dirname(executable);
process.stdout.write(JSON.stringify({
  executable, cwd: process.cwd(), args: process.argv.slice(2),
  files: fs.readdirSync(directory), mode: fs.statSync(directory).mode & 0o777,
}) + '\\n');
console.error('test stderr');
if (process.env.TEST_SIGNAL) process.kill(process.pid, process.env.TEST_SIGNAL);
process.exitCode = Number(process.env.TEST_STATUS || '0');
`,
    { mode: 0o700 },
  );

  function run(args, { platform, env = {}, wrapper = WRAPPER } = {}) {
    const nodeArgs = platform
      ? [
          '--import',
          `data:text/javascript,Object.defineProperty(process,'platform',{value:'${platform}'})`,
        ]
      : [];
    return spawnSync(process.execPath, [...nodeArgs, wrapper, ...args], {
      cwd,
      encoding: 'utf8',
      env: {
        ...process.env,
        PATH: `${root}:${dirname(process.execPath)}:${process.env.PATH}`,
        TMPDIR: temp,
        TEST_BINARY: original,
        ...env,
      },
    });
  }

  return { root, cwd, temp, original, run };
}

test(
  '非 macOS 直接调用原生 Cargo，保留参数、目录和失败退出码',
  { skip: process.platform === 'win32' },
  (t) => {
    const { cwd, temp, run } = fixture(t);
    const args = ['--locked', 'filter', '--', '--exact', 'name with space'];
    const result = run(args, { platform: 'linux' });
    assert.equal(result.status, 23, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), { args: ['test', '--lib', ...args], cwd });
    assert.deepEqual(readdirSync(temp), []);
  },
);

test('macOS 每次从空的私有目录执行副本，并保留参数、目录、标准流和退出码', MAC_ONLY, (t) => {
  const { root, cwd, temp, original, run } = fixture(t);
  const originalBytes = readFileSync(original);
  const wrapper = join(root, 'runner with space.mjs');
  copyFileSync(WRAPPER, wrapper);
  const testArgs = ['--exact', 'name with space', 'quote"and\\slash'];
  const args = ['--locked', '--features', 'feature-a,feature-b', 'filter', '--', ...testArgs];
  const directories = [];
  const configs = [];
  for (const status of [0, 37]) {
    assert.deepEqual(readdirSync(temp), []);
    const result = run(args, { env: { TEST_STATUS: String(status) }, wrapper });
    assert.equal(result.status, status, result.stderr);
    assert.match(result.stderr, /^test stderr\r?\n$/);
    const [{ runnerConfig, ...cargo }, program] = result.stdout.trim().split('\n').map(JSON.parse);
    assert.deepEqual(cargo, { args: ['test', '--lib', ...args], cwd });
    configs.push(runnerConfig);
    const directory = dirname(program.executable);
    assert.equal(dirname(directory), temp);
    assert.equal(basename(program.executable), basename(original));
    assert.deepEqual(program, {
      executable: program.executable,
      cwd,
      args: testArgs,
      files: [basename(original)],
      mode: 0o700,
    });
    assert.equal(existsSync(directory), false);
    assert.deepEqual(readdirSync(temp), []);
    assert.deepEqual(readFileSync(original), originalBytes);
    directories.push(directory);
  }
  assert.notEqual(directories[0], directories[1]);
  assert.equal(configs[0], configs[1]);
});

test('macOS 复制失败时不执行测试，且清理临时目录', MAC_ONLY, (t) => {
  const { root, temp, run } = fixture(t);
  const result = run(['--', 'unused'], { env: { TEST_BINARY: join(root, 'missing') } });
  assert.equal(result.status, 1, result.stderr);
  assert.match(result.stderr, /missing/);
  assert.doesNotMatch(result.stderr, /test stderr/);
  assert.deepEqual(readdirSync(temp), []);
});

test('macOS 测试程序被信号终止时仍清理副本', MAC_ONLY, (t) => {
  const { temp, run } = fixture(t);
  const result = run(['--', 'unused'], { env: { TEST_SIGNAL: 'SIGTERM' } });
  assert.equal(result.signal, 'SIGTERM', result.stderr);
  assert.deepEqual(readdirSync(temp), []);
});

test('macOS 副本在交给系统执行前保留有效代码签名和 quarantine 属性', MAC_ONLY, (t) => {
  const { root, temp, run } = fixture(t);
  const binary = join(root, 'signed-sh');
  const hook = join(root, 'verify-copy.cjs');
  const quarantine = '0081;00000000;dev-dock-runner-test;';
  copyFileSync('/bin/sh', binary);
  const xattr = spawnSync('/usr/bin/xattr', ['-w', 'com.apple.quarantine', quarantine, binary], {
    encoding: 'utf8',
  });
  assert.equal(xattr.status, 0, xattr.stderr);
  // 只在测试中截获执行请求，以验证属性而不实际启动有 quarantine 标记的程序。
  writeFileSync(
    hook,
    `const assert = require('node:assert/strict');
const cp = require('node:child_process');
const { basename } = require('node:path');
const spawn = cp.spawn;
cp.spawn = (command, args, options) => {
  if (basename(command) !== 'signed-sh') return spawn(command, args, options);
  assert.notEqual(command, process.env.TEST_BINARY);
  cp.execFileSync('/usr/bin/codesign', ['--verify', command]);
  const value = cp.execFileSync('/usr/bin/xattr', ['-p', 'com.apple.quarantine', command], {
    encoding: 'utf8',
  });
  // 系统可能为副本重写 quarantine 内容，但不能丢失这个属性。
  assert.notEqual(value.trim(), '');
  process.stdout.write('signed copy verified\\n');
  return spawn('/usr/bin/true', [], options);
};
require('node:module').syncBuiltinESMExports();
`,
  );
  const result = run(['--', 'unused'], {
    env: { TEST_BINARY: binary, NODE_OPTIONS: `--require=${JSON.stringify(hook)}` },
  });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /signed copy verified/);
  assert.deepEqual(readdirSync(temp), []);
});
