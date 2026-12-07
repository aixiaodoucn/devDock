import { spawn } from 'node:child_process';
import { mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { constants, tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const RUN_COPY = '--dev-dock-run-test-copy';
const FORWARDED_SIGNALS = ['SIGHUP', 'SIGINT', 'SIGTERM'];

async function run(command, args) {
  const child = spawn(command, args, { stdio: 'inherit' });
  const forward = FORWARDED_SIGNALS.map((signal) => [signal, () => child.kill(signal)]);
  for (const [signal, handler] of forward) process.on(signal, handler);
  try {
    return await new Promise((done, reject) => {
      child.once('error', reject);
      child.once('close', (code, signal) => done({ code, signal }));
    });
  } finally {
    for (const [signal, handler] of forward) process.off(signal, handler);
  }
}

async function runTestCopy(binary, args) {
  const source = resolve(binary);
  // macOS 的 /var 是符号链接；更新器测试要求可执行文件路径不含链接。
  const directory = mkdtempSync(join(realpathSync(tmpdir()), 'dev-dock-rust-test-'));
  try {
    const copy = join(directory, basename(source));
    // macOS 的 cp -p 保留可执行权限、代码签名和包括 quarantine 在内的扩展属性。
    const copied = await run('/bin/cp', ['-p', source, copy]);
    return copied.code === 0 ? await run(copy, args) : copied;
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

async function main(args) {
  if (process.platform !== 'darwin') return run('cargo', ['test', '--lib', ...args]);
  if (args[0] === RUN_COPY) return runTestCopy(args[1], args.slice(2));

  // 独立的 cfg 键不会覆盖用户配置：Cargo 优先使用精确 target runner，多个 cfg runner 匹配时会报错。
  const arch = { arm64: 'aarch64', x64: 'x86_64' }[process.arch];
  if (!arch) return run('cargo', ['test', '--lib', ...args]);
  const cfg = `cfg(all(target_os = "macos", target_arch = "${arch}", not(dev_dock_isolated_test_runner_disabled)))`;
  const runner = [process.execPath, fileURLToPath(import.meta.url), RUN_COPY];
  return run('cargo', [
    'test',
    '--lib',
    '--config',
    `target.${JSON.stringify(cfg)}.runner=${JSON.stringify(runner)}`,
    ...args,
  ]);
}

try {
  const { code, signal } = await main(process.argv.slice(2));
  process.exitCode = code ?? (signal ? 128 + constants.signals[signal] : 1);
  if (signal) process.kill(process.pid, signal);
} catch (error) {
  console.error(`Rust 测试脚本执行失败：${error.message}`);
  process.exitCode = 1;
}
