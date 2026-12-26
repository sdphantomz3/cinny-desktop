import { spawn } from 'node:child_process';
import { copyFileSync, rmSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const cinnyDir = resolve(root, 'cinny');
const lockSource = resolve(root, 'src-tauri', 'lock.html');
const lockTarget = resolve(cinnyDir, 'lock.html');

// Vite serves files from the cinny root in dev, so place the standalone lock
// screen there while the dev server runs and remove it afterwards.
copyFileSync(lockSource, lockTarget);

let child;
const cleanup = () => {
  try {
    rmSync(lockTarget, { force: true });
  } catch {
    // ignore
  }
};
const shutdown = (code) => {
  cleanup();
  process.exit(code ?? 0);
};

process.on('exit', cleanup);
process.on('SIGINT', () => {
  if (child) child.kill();
  shutdown(0);
});
process.on('SIGTERM', () => {
  if (child) child.kill();
  shutdown(0);
});

child = spawn('npm', ['start'], {
  cwd: cinnyDir,
  stdio: 'inherit',
  shell: true,
});
child.on('error', (err) => {
  console.error(err);
  shutdown(1);
});
child.on('exit', (code) => shutdown(code ?? 0));
