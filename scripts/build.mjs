import { spawnSync } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const cinnyDir = resolve(root, 'cinny');

const result = spawnSync('npm', ['run', 'build'], {
  cwd: cinnyDir,
  stdio: 'inherit',
  shell: true,
});
if (result.error) {
  console.error(result.error);
  process.exit(1);
}
if (result.status !== 0) {
  process.exit(result.status ?? 1);
}

// The lock screen is a standalone page that never loads the Cinny app bundle.
copyFileSync(resolve(root, 'src-tauri', 'lock.html'), resolve(cinnyDir, 'dist', 'lock.html'));
