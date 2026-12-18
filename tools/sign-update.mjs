// Run only on a release tag, after E2E. Sign the exact bytes uploaded to GitHub.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, unlinkSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';

const { version } = JSON.parse(readFileSync('package.json'));
const tag = `v${version}`;
if (process.env.GITHUB_REF_NAME !== tag) throw Error(`Expected tag ${tag}`);
const [os, dir, suffix] = {
  linux: ['linux', 'dist/linux', 'linux_x86_64.AppImage'],
  win32: ['windows', 'dist/windows', 'windows_x64-setup.exe'],
  darwin: ['darwin', 'dist', 'macos_universal.app.tar.gz'],
}[process.platform];
const name = `SpoTEEZ-Presence_${version}_${suffix}`;
const path = join(dir, name);
if (os === 'darwin') {
  const app = process.env.APP;
  execFileSync('tar', ['-czf', path, '-C', dirname(app), basename(app)], {
    env: { ...process.env, COPYFILE_DISABLE: '1' },
  });
}
execFileSync(process.execPath, ['node_modules/@tauri-apps/cli/tauri.js', 'signer', 'sign', '--app-version', version, path]);
const signature = readFileSync(`${path}.sig`, 'utf8').trim();
if (!signature) throw Error('Missing update signature');
unlinkSync(`${path}.sig`);
const url = `https://github.com/loneywork/spoteez-presence/releases/download/${tag}/${name}`;
const platforms = { [`${os}-x86_64`]: { url, signature } };
if (os === 'darwin') platforms['darwin-aarch64'] = platforms['darwin-x86_64'];
writeFileSync(join(dir, `latest-${os}.json`), JSON.stringify({ version, platforms }, null, 2));
