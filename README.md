# Cinny desktop

<a href="https://github.com/cinnyapp/cinny-desktop/releases">
  <img alt="GitHub release downloads" src="https://img.shields.io/github/downloads/cinnyapp/cinny-desktop/total?style=social"></a>

Cinny is a matrix client focusing primarily on simple, elegant and secure interface. The desktop app is made with Tauri.

## Download

Installers for macOS, Windows and Linux can be downloaded from [Github releases](https://github.com/cinnyapp/cinny-desktop/releases). Releases are signed with a [Ed25519](https://ed25519.cr.yp.to/) public-key.

Operating System | Download
---|---
Windows | <a href='https://github.com/cinnyapp/cinny-desktop/releases/latest/download/Cinny_desktop-x86_64.msi'>Cinny.msi</a> · <a href='https://scoop.sh/#/apps?q=cinny'>Install via Scoop</a>
Windows ARM64 | <a href='https://github.com/cinnyapp/cinny-desktop/releases/latest/download/Cinny_desktop-aarch64.exe'>Cinny.exe</a>
macOS | <a href='https://github.com/cinnyapp/cinny-desktop/releases/latest/download/Cinny_desktop-universal.dmg'>Cinny.dmg</a> · <a href='https://github.com/cinnyapp/cinny-desktop/releases/latest/download/Cinny_desktop-universal.app.tar.gz'>Cinny.app</a>
Linux | <a href='https://github.com/cinnyapp/cinny-desktop/releases/latest/download/Cinny_desktop-x86_64.AppImage'>Cinny.AppImage</a> · <a href='https://flathub.org/apps/details/in.cinny.Cinny'>Flatpak</a>

Decoded public key:
> RWRflTUQD3RHFtn25QNANCmePR9+4LSK89kAKTMEEB4OKpOFpLMgc64z

To verify release files, you need to download [minisign](https://jedisct1.github.io/minisign/) tool and [decode](https://www.base64decode.org/) the *.sig* file before running:
>  minisign -Vm ***RELEASE_FILE.msi.zip*** -P RWRflTUQD3RHFtn25QNANCmePR9+4LSK89kAKTMEEB4OKpOFpLMgc64z -x ***Decoded_SINGATURE.msi.zip.sig***

## Local development

Firstly, to setup Rust, NodeJS and build tools follow [Tauri documentation](https://v2.tauri.app/start/prerequisites/).

Now, to setup development locally run the following commands:
* `git clone --recursive https://github.com/cinnyapp/cinny-desktop.git`
* `cd cinny-desktop/cinny`
* `npm ci`
* `cd ..`
* `npm ci`

To build the app locally, run:
* `npm run tauri build`

To start local dev server, run:
* `npm run tauri dev`

## Encrypted vault lock

Cinny desktop is gated by a passphrase lock screen that is completely independent of Matrix.
The lock screen is a standalone page rendered before the Cinny bundle or WebView profile is
loaded.

* **At rest:** each account slot's entire WebView profile (localStorage, IndexedDB, Matrix
  sessions, tokens, crypto stores and cookies) is stored inside its own encrypted vault in
  `vaults/<id>.cinnyvault` in the app data directory. It is encrypted with AES-256-GCM using
  a key derived from its passphrase with Argon2id (64 MiB, t=3, p=2). File names inside the
  profile are encrypted too.
* **Multiple independent Matrix accounts:** every vault slot has its own passphrase and its
  own WebView profile. Entering a passphrase unlocks only that slot's Matrix account and
  decrypts its profile into the runtime directory. Other slots stay encrypted and their
  Matrix sessions are never loaded, so a normal account cannot see that other accounts exist.
* **Admin account:** the first account slot created is the admin slot. When unlocked as the
  admin, a full-page **Vault accounts** management page is available inside Cinny (the
  floating `Vault` button) for adding slots, renaming/removing slots, changing the admin
  passphrase, and changing another slot's passphrase. Normal slots never show this button
  and all management commands are rejected unless the active slot is admin.
* **Locked state:** no Cinny window exists and the plaintext profile directory is securely
  removed. Another Windows account or an offline disk reader only sees encrypted vaults.
* **Tray + sync on close:** closing the Cinny window hides it to the system tray and shows an
  orange/yellow dot on the tray icon while local/Matrix sync activity settles. Once quiet,
  the vault is encrypted, the plaintext profile is wiped, and the app stays locked in the
  tray. Clicking the tray icon opens the minimal passphrase prompt.
* **Unread tray dot:** while unlocked, if the latest Matrix `/sync` reports unread
  notifications, the tray icon shows a green dot. The dot is cleared when you unlock again
  or lock; while locked in the tray no live notifications are fetched so no green dot appears.
* **Global shortcuts (work anywhere in Windows):**
  - `Shift+Alt+L` — lock silently to the tray (or open the passphrase prompt if already locked)
  - `Shift+Alt+C` — lock silently and close/hide the app to the tray in the background
  - `Shift+Ctrl+Q` — hide everything, remove the tray icon immediately, lock silently and quit
* **Auto-lock:** still locks after 5 minutes of system inactivity (`CINNY_AUTO_LOCK_SECONDS`, `0` disables).
* **Portable mode:** if a file named `cinny.portable` sits next to `Cinny.exe`, all vault/profile data
  stays in a `data` folder next to the executable (no `%LOCALAPPDATA%` writes). You can also set
  `CINNY_DATA_DIR` to point elsewhere (for example an encrypted USB drive or RAM disk).
  To move to another computer, copy the portable folder (or zip/unzip it) with `Cinny.exe`,
  `WebView2Loader.dll` and `cinny.portable`; enter your passphrase there and log back into Matrix
  if needed. To reset everything, exit Cinny and delete its `data` folder.

### Building a portable binary

```powershell
npm run build
# or directly:
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-all.ps1
```

This initializes the `cinny` submodule if needed, installs npm dependencies if missing, builds the
frontend and lock page, compiles the Rust/Tauri executable with `custom-protocol` (updater disabled),
and copies the portable output to `dist-bin\Cinny.exe` (with `WebView2Loader.dll`). Use
`-DebugBuild` for a debug build.
* **Passphrase:** any non-empty passphrase can be used; each slot's passphrase must be unique.
  There is no recovery if it is forgotten. Losing the admin passphrase means the admin vault
  cannot be decrypted.

### Minimizing local traces

A native Windows executable inevitably leaves execution metadata on the host (Prefetch/Amcache,
UserAssist/MUICache, event logs, Defender history, pagefile/crash traces). To minimize or avoid
traces:

* Keep `Cinny.exe` (and `WebView2Loader.dll`) only on an encrypted removable drive or VeraCrypt file
  container, never on the internal disk, and point `CINNY_DATA_DIR` there too.
* Better: run it inside Windows Sandbox or a disposable VM snapshot and discard/revert the sandbox or
  VM after use. You can also run from a RAM disk and discard it on shutdown.
* App self-trace is limited to the data directory (`CINNY_DATA_DIR` or `%LOCALAPPDATA%\in.cinny.app`);
  the window-state plugin was removed so no extra app config file is written. The active profile is
  wiped on lock/quit, but WebView2/Windows OS-level artifacts and storage wear-leveling still apply.

### Threat model / limits

The vault protects data at rest when Cinny is locked (and the main window does not exist
while locked). It cannot protect against a machine administrator who has live control of
the system while Cinny is unlocked: such a user can keylog the passphrase, dump process
memory, modify the executable to bypass the lock, or read the temporary profile directory
during an unlocked session. It also does not erase data copied elsewhere by Windows such
as notification history, crash dumps, the pagefile, hibernation files or backups, and
secure overwrite does not guarantee physical erasure on SSDs. For protection against an
administrator with physical access, combine this with full-disk encryption and lock the
OS session when you step away.

## License
Cinny Project  
Copyright © 2024–present Ajay Bura  
https://cinny.in  

Cinny is licensed under the GNU Affero General Public License, 
Version 3 of the License (AGPL-3.0-only).
You may obtain a copy of the License at https://www.gnu.org/licenses/agpl-3.0.html
