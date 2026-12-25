# Prism

**One browser. Infinite shapes. Maximum security.**

Prism is a lightweight, modular, security-first browser for desktop Linux —
**built in Rust on [RattleKit](https://github.com/RONNCC/rattler) and the OS
webview (WebKitGTK)**. It never bundles an engine, starts in milliseconds,
blocks trackers before they load, and ships with a **built-in Browser Lock**:
one keystroke hides your whole session — no extension, no separate app.

```
Rust host · RattleKit · WebKitGTK (OS webview) · Wayland-first · .deb / AppImage
```

## Why this stack (very lightweight, on purpose)

| | Prism (RattleKit) | Chromium fork (original plan) |
|---|---|---|
| Binary | ~2 MB host + OS webview | 100+ MB app, ~100 GB build tree |
| Engine | WebKitGTK, ships with your distro | Blink, vendored forever |
| Build time | ~1 min (153 crates) | hours on a build machine |
| Security sync | distro updates WebKitGTK for you | 2-week upstream rebase treadmill |
| Language | Rust end to end (host + logic) | C++ patches on C++ Chromium |

The engine decision was revised by the project owner: Chromium is out,
**Rust + RattleKit is in**. The original spec (`docs/SPEC.md`) is kept for the
product thinking; `docs/DECISIONS.md` records the pivot and what it changes.

## What works today (Phase 0)

- **Browser shell** — tab strip, toolbar, omnibox (search-first, no Google by
  default), back/forward/reload/zoom, pinned tabs, groups, session restore.
- **Browser Lock** (built-in, part of the host):
  - `Ctrl+Shift+L` or the toolbar button locks **every** window in one motion;
  - tabs, scroll, forms and media position survive — **nothing reloads**;
  - a full-window lock overlay shows *no page content, no tab titles*;
    media pauses; the window title blanks (Alt-Tab / taskbar learn nothing);
  - unlock with a **PIN** — Argon2id hash in the OS keyring, never plaintext;
  - auto-lock on idle (default 15 min) and on **system sleep** (logind
    `PrepareForSleep`); idle detection on GNOME (Mutter) and KDE (ScreenSaver);
  - **Settings (Shield) Lock**: sensitive settings need the PIN to change;
  - rate limiting: 5 failures → PIN disabled + fallback offered; 10 → 30 s
    cooldown; optional wipe-after-20, labelled, **off** by default;
  - honest limits stated in the UI: this locks the *session*, not the disk.
- **Prism Shield** — navigation-level tracker/ad blocking (default list ships
  in the package — first launch works offline), HTTPS-Only mode, and a live
  privacy dashboard ("the proof screen").
- **prism:// pages** — new tab, shield dashboard, settings, lock screen: served
  locally with per-webview tokens; web pages get **no bridge** into Prism.

## Repository layout

| Path | What it is |
|---|---|
| `host/` | The Rust host: RattleKit app, webviews, commands, lock choreography |
| `crates/prism-lock` | Lock core: Argon2id hashing, rate limiter, state machine (unit-tested) |
| `crates/prism-shield` | Blocking engine: blocklist, HTTPS upgrades, stats (unit-tested) |
| `crates/prism-tabs` | Tab model + session persistence (unit-tested) |
| `ui/` | The chrome and the prism:// pages — also the design preview |
| `framework/` | Vendored RattleKit @ `8445ec0` (Apache-2.0) |
| `framework/patches/` | The patch series Prism adds to RattleKit (verified in CI) |
| `packaging/` | `.deb` (cargo-deb) + AppImage; `.desktop`, launcher, icon |
| `scripts/vendor-check.sh` | Proves upstream + patches reproduce `framework/` |
| `brand/` | Logo + mark concept |
| `docs/` | Spec, architecture, Browser Lock spec, decision log |

## Get Prism (download)

- **Releases** — permanent `.deb` builds: <https://github.com/nurulanam/Prism/releases>
- **CI artifacts** — every green run packages a `.deb` (90-day retention):
  <https://github.com/nurulanam/Prism/actions>

**Install (Ubuntu/Debian):**

```bash
sudo apt install ./prism-browser_0.1.0_amd64.deb
```

## Troubleshooting

**Blank window?** 0.1.2 fixed the root cause (the app-shell webview was created hidden, so nothing ever rendered — see `docs/DECISIONS.md` D-007). 0.1.1+ also ships WebKitGTK's rendering workarounds
(`WEBKIT_DISABLE_DMABUF_RENDERER=1`, `WEBKIT_DISABLE_COMPOSITING_MODE=1`
unless you set them yourself; `WEBKIT_DISABLE_COMPOSITING_MODE=0` opts back
into GPU rendering). If 0.1.0 stays blank after upgrading, also unload the
AppArmor profile 0.1.0 shipped (0.1.1 no longer installs one):

```bash
sudo rm -f /etc/apparmor.d/opt.prism-browser.prism
sudo apparmor_parser -R /etc/apparmor.d/opt.prism-browser.prism 2>/dev/null || true
```

**Nothing responds (UI renders, clicks do nothing)?** Fixed in 0.1.3 (the
chrome invoked dispatcher keys as command names — D-008). Run `prism` from a
terminal: every command failure now prints `[prism] command <name> failed:
<reason>`.

**Diagnostics:** run `prism` from a terminal — startup and page-load lines are
printed with a `[prism]` prefix; `prism --version` prints the version. Include
that output in a bug report.

## Windows (experimental)

0.1.6 ships the first Windows build (`prism_<version>_windows_x64_experimental.zip`
on the [Releases](https://github.com/nurulanam/Prism/releases) page — needs the
WebView2 runtime that ships with Windows 10/11). Framework patch 0004 brings
the chrome-strip + content layout to WebView2 and translates the canonical
`prism://` URLs to WebView2's `http://<scheme>.localhost` form.

**Works:** the chrome, tabs, navigation, search, Shield, manual Browser Lock
(`Ctrl+Shift+L`), PIN via Windows Credential Manager. **Not yet:** auto-lock on
idle/sleep (D-Bus is Linux-only) and an installer — expect rough edges.

**Reporting a Windows problem:** release builds have no console window; every
diagnostic (including panics with backtraces) lands in
`%APPDATA%\com.prism.Browser\prism.log` — attach it to the report.

## Uninstall

```bash
sudo apt purge -y prism-host     # 0.1.0's package name (0.1.1+ ships as `prism-browser`)
```

0.1.0 also shipped an AppArmor profile; make sure it is unloaded and gone
(0.1.1+ ships no profile at all):

```bash
sudo apparmor_parser -R /etc/apparmor.d/opt.prism-browser.prism 2>/dev/null || true
```

Optional — remove profile data and cache (the purge above already removes
the binary, launcher and desktop file):

```bash
rm -rf ~/.local/share/com.prism.Browser ~/.cache/com.prism.Browser
```

The Browser Lock PIN hash lives in your system keyring (Secret Service). To
remove it too, open "Passwords and Keys" (seahorse), search for
`com.prism.Browser` and delete the entry.

**Upgrading from 0.1.0:** purge it first (`sudo apt purge -y prism-host`) —
0.1.1 owns the same paths (`/opt/prism-browser/prism`, the desktop file), so
installing over 0.1.0 fails with a dpkg file conflict.

## Build & run (a Linux desktop with WebKitGTK)

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev   # Ubuntu/Debian
cargo build --release -p prism-host
./target/release/prism-host
```

CI builds, tests and packages on every push: patch-series integrity, unit
tests, release build, and a `.deb` artifact.

## The framework patch series

RattleKit 0.0.1 is an app framework; a browser needs a few more webview ops.
Prism vendors it at a pinned SHA and adds exactly two patches:

- `0001-runtime-webview-ops.patch` — per-webview packing (chrome strip vs
  filling content), show/hide (tab switch, lock screen), navigate, close,
  back/forward, zoom, current URL, per-webview navigation policy and
  page-load events;
- `0002-app-content-webviews.patch` — thin `AppHandle` wrappers for the above.

CI fails if `upstream + patches ≠ framework/` — no untracked local edits,
ever. Future RattleKit syncs are patch rebases, exactly like the spec's
Chromium plan promised.

## Roadmap

Phase 0 (here) → Phase 1: full lock hardening (master password + PAM unlock,
per-profile locks, private-window lock on minimize), split view, workspaces,
containers → Phase 2: content-filter sub-resource blocking, fingerprint
randomization, DoH, extension store → see `docs/SPEC.md` §11 for the full plan.

## License

Prism: GPL-3.0-or-later. Vendored RattleKit: Apache-2.0 (kept intact in
`framework/`). WebKitGTK belongs to your distro.
