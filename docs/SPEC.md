# PRISM — MVP Product Specification & Roadmap

**Version:** 1.1 — MVP Planning Draft (updated)  
**Date:** 23 December 2026  
**Platform first:** Desktop Linux  
**Base:** Chromium / Blink — **final decision** (fork, not a from-scratch engine)  
**Name chosen:** Prism  
**Built-in Browser Lock:** Yes — core security feature (see §7.7)  
**UI deliverable note:** Standalone HTML UI design / mockup file removed. Prism's UI is built natively inside Chromium (C++ Views + Chromium WebUI only), not as a separate HTML design file.

> **One browser. Infinite shapes. Maximum security.**
>
> Prism is a lightweight, modular, highly customizable, security-first browser for desktop Linux. It starts lean, blocks trackers before they load, uses far less RAM than Chrome, lets users add only the modules they actually want, and ships with a built-in Browser Lock — no extension or separate app needed.

### Changelog — v1.1
- **Chromium base confirmed as final.** Gecko/Firefox base is dropped; all work is on a Chromium/Blink fork (§5).
- **Built-in Browser Lock added** as a core MVP feature: instant lock, auto-lock, PIN / master-password / Linux system-auth unlock, and a Settings (Shield) Lock (§7.7).
- **Standalone HTML UI design removed** (`prism-ui-mockup.html` deleted). No HTML mockup is part of this deliverable.

---

## 1. Executive Summary

### The problem

- Chrome has ~69.6% of worldwide browser share and Safari ~16.2% — the market is dominated by two closed, data-collecting browsers.
- Chrome is fast, but heavy: in independent 15-tab tests Chrome used 5,737 MB RAM vs 3,329 MB for Brave and 3,101 MB for Thorium.
- Brave is private but not especially light or customizable. Vivaldi is extremely customizable but overwhelming. Zen is beautiful but desktop-only and Firefox-based. Arc — the best-known "new" browser — shut down on 22 December 2026.
- Google permanently disabled Manifest V2 extensions on 24 July 2025, breaking the full version of uBlock Origin in Chrome. Users who want real blocking now have to switch browsers.
- 71% of surveyed US adults say their browser is missing something: speed (24%), built-in ad blocker (19%), VPN (16%), built-in AI (15%), tracking protection (13%), dark mode for all sites (13%).

### Prism's wedge

> **Security + Lightness + Modularity in one install — with no account, no telemetry, and no bloat by default.**

Prism does not try to be "everything" like Opera or Vivaldi. The core browser is small. Extra capability comes from **modules** the user installs and enables. If a module is disabled, it has no UI, no background process, and no network activity.

On top of Shields, Prism ships a **built-in Browser Lock**: lock every window in one keystroke, auto-lock when you step away, and unlock only with your PIN, master password, or Linux system authentication. Other browsers make you install an extension or lock the whole OS — Prism locks just the browser, and it is part of the Chromium base, not an add-on.

### Positioning

| If you are… | Prism is… |
|---|---|
| A privacy-conscious everyday user | Brave-level blocking, but lighter and easier |
| Leaving your laptop unattended | Built-in Browser Lock — one keystroke, no extension |
| On a 4–8 GB RAM laptop | A browser that stays usable with 20+ tabs |
| An Arc refugee | The closest live successor: vertical tabs, Spaces/Workspaces, split view, import tool |
| A power user | Vivaldi-level control, but with presets so beginners are not lost |
| A Linux user | First-class Linux: Wayland-first, native packaging, no Chrome-for-Linux afterthought |

### What Prism is NOT (MVP non-goals)

- Not a new rendering engine from scratch.
- Not an AI-agent browser (no autonomous browsing in logged-in sessions).
- Not a crypto wallet / rewards browser.
- Not a built-in email client, calendar, or RSS suite.
- Not account-gated. No sign-in required to use the browser.

---

## 2. Market & Competitive Context (December 2026)

| Browser | Engine | Strength | Weakness Prism exploits |
|---|---|---|---|
| Chrome | Blink | Speed, extensions, 69.6% share | Heavy RAM, data collection, MV2 killed |
| Safari | WebKit | Fast on Apple, battery-efficient | Apple-only, no split view |
| Edge | Blink | Sleeping Tabs, Windows integration | Microsoft telemetry, Windows-first |
| Firefox | Gecko | Strong privacy, customization | Heavier, slower for some web apps |
| Brave | Blink | Shields on by default, Tor windows | Not very light, crypto/AI clutter |
| Vivaldi | Blink | Deepest customization | Overwhelming UI, proprietary UI layer |
| Zen | Gecko | Beautiful, Spaces, split view (4 tabs) | Beta, small team, no mobile |
| Arc | Blink | Best modern UX | **Shut down 22 Dec 2026** |
| Opera | Blink | Free VPN, Aria AI, sidebar | Heavy (6,141 MB in one 15-tab test) |

### Key market insights used in this spec

1. **Privacy alone is not enough.** Brave reports 128.3M monthly active users yet only ~0.38% page-view share. Users need speed and familiarity too.
2. **Lightness is a security feature.** Blocking ads/trackers before they load both protects privacy *and* saves RAM/CPU. Brave used 42% less RAM than Chrome largely for this reason.
3. **Tab management is now table stakes.** Chrome added split view (Feb 2026) and vertical tabs (Apr 2026); Firefox added both in 2025–26. Prism must ship vertical tabs, groups, split view and workspaces in MVP — not as "future" features.
4. **AI is expected but distrusted.** Agents acting in logged-in sessions can be hijacked by malicious pages ("prompt injection"). Prism ships AI only as an optional, local-first module in Phase 2 — no autonomous agent in MVP.
5. **The Arc exit creates a real migration moment.** Arc data is being deleted. Anyone who exported tabs/bookmarks/passwords needs a fast, trustworthy import path into Prism.

---

## 3. Target Users (Personas)

### P1 — Maya, 24, student on a 4 GB laptop (primary)
Low-end hardware, low bandwidth, many tabs. Wants pages to load fast, battery to last, and no pop-ups. Technical skill: low. Needs defaults that are already safe.

### P2 — Arif, 32, developer / power user
Runs 30+ tabs, web apps (Figma, Notion, GitHub). Wants vertical tabs, workspaces, keyboard-first control, per-site rules, and a real ad-blocker (full uBlock Origin).

### P3 — Sarah, 29, Arc refugee
Loved Arc's sidebar, Spaces, Peek previews, hidden chrome. Lost her browser on 22 Dec 2026. Wants the same workflow in a browser that will be maintained and is more private.

### P4 — Family / first-time Linux user
Installs Ubuntu or Fedora. Does not want to read 200 privacy toggles. Wants one "Make my browsing safer" button and a clean browser.

### P5 — Privacy-conscious professional
Banking, health, work accounts. Needs containers, password manager, fingerprint protection, and proof (dashboard) that protection is working.

**Design rule:** Defaults must serve P1 and P4. Power features must exist for P2 without punishing P1.

---

## 4. Product Principles

1. **Light first.** Every feature must justify its RAM, startup time, and binary size.
2. **Secure by default, understandable always.** Blocking on, HTTPS-only on, fingerprint protection on — with a plain-language explanation on the first run.
3. **Modular, not monolithic.** Core + opt-in modules. Disabled = truly absent.
4. **Customizable, but with presets.** Simple / Balanced / Power User. Never "200 toggles or nothing."
5. **No telemetry, no account.** Local-first data. Open source (including the UI layer — unlike Vivaldi).
6. **Linux is the product, not a port.** Wayland-first, native packages, distro-friendly, works on low-end hardware.
7. **Compatibility is a feature.** Chrome extensions and Web Apps must keep working. A secure browser that breaks banking sites is unusable.
8. **AI is a module, not the browser.** Optional, local-first, no training on user chats.
9. **Locked when you're away.** The built-in Browser Lock is always one keystroke away, works per-profile, and never needs an extension. Locking the browser must not kill tabs, forms, or media position.

---

## 5. Engine & Technology Decision — Chromium Base (Final)

### Decision: Fork Chromium / Blink — FINAL, no Gecko alternative

Prism is built **on the Chromium base**. This is a final decision for v1.0 and beyond: no Gecko/Firefox fork, no dual-engine plan. All engineering, testing, packaging, and security work targets one base — Chromium (Blink rendering, Chromium Net, Chromium sandbox / site isolation).

| Criterion | Chromium (chosen — final) | Gecko / Firefox (dropped) |
|---|---|---|
| Web compatibility | Highest (same as Chrome) | Good, but some sites/web apps differ |
| Extension ecosystem | Chrome Web Store + own Prism store, full MV2 | Firefox Add-ons only |
| Linux maturity | Excellent, huge community | Good |
| Performance ceiling | High; proven in Brave/Edge | Lower in some benchmarks |
| Privacy diversification | Same engine as Chrome — a real weakness | Independent engine = defence in depth |
| Maintenance burden | Huge upstream, but well-documented patch flow | Also huge; smaller Prism team advantage |

**Trade-off accepted:** Prism shares Blink's attack surface with Chrome. Mitigation: keep security patches on a 2-week upstream cycle (like Chrome), site isolation, sandboxing, and Prism Shield's fingerprint randomization.

### Chromium base — how Prism uses it

- **One upstream tag at a time.** Lock a Chromium stable tag for each Prism release (e.g. Chromium 140+); never build against `HEAD`. Sync security fixes on the 2-week cycle.
- **Patch-series only.** Every Prism change (branding, Shields, Browser Lock, performance) is a numbered patch in `prism/patches/` applied on top of clean Chromium. No random local edits in the Chromium tree.
- **Prism branding, Chromium compatibility.** Product name, icon, default search, and user agent identify as Prism (with the Chromium version disclosed for compatibility). No Google sign-in, no Google Variations/field trials, no RLZ, no Google update/translation services.
- **Browser Lock is built into the base, not bolted on.** `BrowserLockService` lives in `chrome/browser/prism/lock/` in the Chromium tree, hooks into Chromium's window/profile/tab lifecycle, and works on every Prism window — it is not an extension, module, or separate app (§7.7).
- **Native UI only.** Browser UI is Chromium C++ Views; settings/shield pages use Chromium's internal WebUI system. There is no standalone HTML app or HTML design file for the browser UI (the previous HTML mockup has been removed).

### Starting point

- Start from a clean Chromium tag, apply an "ungoogled" patch set (remove Google Variations / field trials, RLZ, Safe Browsing phone-home, Google update / translation / sign-in services), then add Prism patches on top.
- Maintain patches as a **numbered patch series** with scripts (`prism/patches/*.patch`), not random local edits. Automate upstream sync so a new Chromium version is a rebase, not a rewrite.
- Do **not** fork Google's closed-source Safe Browsing binary without a clear legal/licensing review. Phase 1 uses local blocklists + user-configurable HTTPS threat lists; evaluate Safe Browsing equivalents later.

### Stack

- **Engine/UI shell:** C++ (Chromium), GN + Ninja, depot_tools. Browser UI is native Chromium Views (C++).
- **Prism WebUI surfaces (settings, shield dashboard, new tab, module store):** TypeScript inside Chromium's internal WebUI system only — no standalone HTML design file, no external web app. Lock screen is a native Chromium Views overlay, not a web page.
- **Blocking engine:** Chromium content settings + Prism filter-list engine (EasyList / EasyPrivacy / uBlock Origin lists, user-importable lists), process-decoupled so blocking can be updated without a browser restart.
- **Build & packaging:** Linux buildbots; packages in §10.
- **CI:** Automated Chromium sync check, unit tests for Shield rules, smoke tests on Ubuntu 24.04 + Fedora 43 (Wayland and X11), package linting.

---

## 6. Architecture — Core + Modules

```
┌──────────────────────────────────────────────────────────────┐
│  Prism Shell (tabs, toolbar, window)                          │
│  + Browser Lock overlay (native Views lock screen)             │
├──────────────────────────────────────────────────────────────┤
│  Prism Shield        │  Prism Privacy        │  Prism Perf   │
│  ad/tracker block    │  fingerprint, HTTPS,  │  tab hibernate│
│  cookie isolation    │  DoH, containers      │  RAM dashboard│
├──────────────────────────────────────────────────────────────┤
│  BROWSER LOCK SERVICE  (instant / auto-lock, PIN, PAM)         │
│  MODULE REGISTRY  (enable/disable, permissions, lifecycle)   │
│  [AI Assistant] [Translator] [Notes] [VPN] [Reader] …        │
├──────────────────────────────────────────────────────────────┤
│  CHROMIUM BASE (final) / Blink / Net / Sandbox / Site Isolat. │
└──────────────────────────────────────────────────────────────┘
```

### Module rules

- Every module ships with a `manifest.json`: id, version, permissions, UI slots (toolbar / sidebar / new-tab widget), background-process requirement (ideally **none**).
- Disabled modules are unloaded — no timer, no service worker, no network call.
- Modules are installed from the Prism Module Store (curated, signed) or sideloaded by power users. Unsigned sideloading shows a clear warning.
- Built-in modules for v1.0: **Translator, Reader View, Notes, Picture-in-Picture control**. AI Assistant and VPN are Phase 2 modules.
- Modules must not be able to read other modules' private data. Permissions are per-module and revocable.

### Privacy architecture

- No telemetry. Crash reporting is **opt-in, anonymous, local-first** (a crash file is only sent if the user explicitly enables it, with URLs stripped).
- No account. Sync (if added in Phase 2) is end-to-end encrypted and optional; v1.0 syncs only via local export/import files.
- Profile data stays in `~/.config/prism/` (XDG-compliant), with per-profile directories for Work / Personal / Private.
- Open source: engine patches, UI, Shield rules, and build scripts are public. This is a deliberate trust advantage over Brave/Vivaldi's partially closed layers.

---

## 7. MVP Scope (v1.0, Linux Desktop)

### 7.1 Security — "Shields"

| Feature | MVP? | Notes |
|---|---|---|
| Shields ON by default (ads, trackers, scriptlets) | ✅ | No setup required |
| Privacy levels: Essential / Standard / Hardened / Maximum | ✅ | One slider in first-run + settings; granular overrides underneath |
| Fingerprint randomization (per-site, per-session) | ✅ | Canvas / WebGL / fonts / UA noise; goal: non-unique on EFF Cover Your Tracks |
| HTTPS-Only mode + automatic upgrade | ✅ | With per-site exception list |
| DNS-over-HTTPS (default, user-selectable resolver) | ✅ | Never hard-code a single provider |
| WebRTC IP protection (block local IP leak) | ✅ | |
| Third-party cookie blocking (default) + cookie isolation | ✅ | Per-site exceptions |
| Built-in password manager + breach check (local hash check) | ✅ | E2EE vault, no account |
| **Built-in Browser Lock (instant + auto-lock)** | ✅ | PIN / master password / Linux system auth — no extension (§7.7) |
| Phishing / malware blocklist (local, updatable) | ✅ | See Safe Browsing note in §5 |
| Privacy Dashboard (trackers blocked, fingerprint score, per-site report) | ✅ | The "proof" screen — Safari-style privacy report, but live |
| Containers (separate cookie/storage jars) | ✅ | Banking / Work / Social presets |
| Private windows (true in-memory, no disk history) | ✅ | |
| Full Manifest V2 support + own extension store | ✅ | Host full uBlock Origin etc. — key differentiator vs Chrome |
| Permission prompts for camera/mic/location/notifications | ✅ | Per-site, remembered only when user chooses |
| VPN | ❌ Phase 2 | Module, not core |

**Acceptance criteria (security):**
- Fresh install blocks ads/trackers on the top 100 sites with zero configuration.
- Fingerprint test shows a randomized / non-unique result.
- Turning the privacy level to Maximum never silently breaks the browser UI itself.
- No network call is made to any Prism server unless the user opts in (filter-list updates and crash reports are the only exceptions, and both are visible in Settings).

### 7.2 Lightweight — "Performance budget"

| Feature | MVP? | Target |
|---|---|---|
| Smart Tab Hibernation (idle 5/15/30 min, configurable) | ✅ | |
| RAM / CPU dashboard (per tab & per extension) | ✅ | `Shift+Esc`-style panel, in toolbar |
| Block-before-load (ads never download) | ✅ | Via Shields |
| Lite Mode toggle (disables AI, animations, background sync) | ✅ | |
| Data Saver (image compression, block autoplay, data counter) | ✅ | Important for low-bandwidth users |
| Installer size | ✅ | < 120 MB (deb/AppImage) |
| Idle RAM (browser open, 1 tab) | ✅ | < 150 MB target |
| 15-tab mixed test (web apps + news + video) | ✅ | ≤ 3.5 GB, i.e. ~40% less than Chrome's 5.7 GB |
| Startup (SSD, warm) | ✅ | < 1.0 s to first paint |
| Idle CPU | ✅ | < 1% |

Hibernation must restore a tab in < 1 s and never lose form data or scroll position. If a tab cannot be safely hibernated, it stays live and is flagged in the RAM dashboard.

### 7.3 Tabs & Workspaces — "Modular organisation"

- **Vertical tabs** (left or right) and horizontal tabs — switchable, remembered per profile.
- **Tab groups** with names + colours, collapsible.
- **Tab stacks** (two-level nesting) — Vivaldi/Arc-style grouping without extensions.
- **Split View** — up to 4 panes (horizontal / vertical / grid), each independently scrollable.
- **Workspaces** (formerly "Spaces") — separate tab sets with their own start page, theme, and containers. Stored, restorable, exportable.
- **Saved Sessions** — save the current window/workspace, restore later, share as a link list.
- **Tab search / Quick Commands** — one shortcut (Ctrl+K / Ctrl+Shift+P) to search tabs, bookmarks, history, settings and run commands.
- **Peek preview** — hover a tab/link for a thumbnail without switching (Arc-style).
- **Pinned tabs** + per-domain pinned tabs.

### 7.4 Customization — "Your shape"

- **Presets:** Simple (clean, minimal chrome), Balanced (default), Power User (all panels unlocked). Changing preset never deletes user data.
- **Layout editor:** drag any toolbar button anywhere; show/hide address bar, tab bar, sidebar, status bar; compact / chromeless mode.
- **Theme editor:** colour palettes, accent-from-page, scheduled day/night themes, custom wallpapers, corner radius, font choice.
- **Dark mode for all websites** (forced dark, per-site override).
- **Per-site CSS injection** (power feature, stored locally).
- **Keyboard shortcuts & mouse gestures** fully rebindable.
- **New Tab Page:** Speed Dial + widgets (clock, bookmarks, notes). All widgets optional; default is clean.
- **Import tool:** Chrome, Chromium, Brave, Edge, Firefox, Vivaldi, Zen, **and Arc exports** (bookmarks, passwords, history, open-tab lists). One screen, per-item checkboxes.

### 7.5 Everyday features (must not feel like a "privacy toy")

- Bookmarks, history, downloads manager, reading list.
- Built-in PDF viewer with annotations.
- Find in page, page zoom, print.
- Translation module (on by default as a module; private, no page content sent unless user enables cloud translation).
- Local search engine choice (DuckDuckGo / Startpage / Brave Search / custom URL). No Google by default.
- Profiles: Work / Personal / Private, each with separate history, passwords and containers.
- Auto-update (Linux package manager channel + built-in updater with rollback to previous version).

### 7.6 Explicitly out of MVP

- Mobile (Android/iOS) — Phase 3, only after desktop 1.0 is stable.
- AI chat / agent — Phase 2 module, local-first.
- VPN — Phase 2 module.
- Crypto wallet, rewards, built-in mail/calendar/RSS.
- Cloud sync — Phase 2, E2EE only, optional.
- Widevine DRM — evaluate in Beta; if Netflix/Spotify DRM is blocked, document it honestly (Zen has the same issue).

### 7.7 Built-in Browser Lock — "Lock just the browser"

> **No extension. No separate app. No whole-OS lock. Lock every Prism window in one keystroke, and unlock only with something only you have.**

Browser Lock is built into the Chromium base (`chrome/browser/prism/lock/` — `BrowserLockService`). It locks the browser session, not the operating system: tabs, forms, scroll positions, and media playback position are preserved, but page contents are hidden until you unlock.

#### Two kinds of lock

| | Session Lock | Settings / Shield Lock |
|---|---|---|
| What it locks | All open Prism windows, tabs, and profile content | Privacy level, Shields, extension installs, import, and lock settings themselves |
| Trigger | Lock button, shortcut, auto-lock timer, screen lock / suspend | PIN / master password when opening locked settings |
| Purpose | Shoulder-surfing, shared desk, café, handoff to someone else | Stop accidental (or casual) weakening of your privacy settings |
| MVP? | ✅ Yes | ✅ Yes (basic); managed-policy-style profiles later |

#### Session Lock — behaviour

- **Instant lock:** toolbar lock button, `Ctrl+Shift+L` (rebindable), or a mouse gesture. Locks **all** Prism windows at once, including private windows.
- **Auto-lock:** configurable idle timer — Off / 1 / 5 / 10 / 15 / 30 minutes. Default: **15 minutes**; Private windows default to locking on minimize or focus loss.
- **System hooks (Linux):** auto-lock on screen lock, suspend/resume, and lid close (via `org.freedesktop.login1` / `PrepareForSleep` and the desktop session-lock signal), so locking your desktop also locks Prism — and vice versa, Prism's lock never depends on the desktop lock being enabled.
- **While locked:** page contents are replaced by a native lock overlay (no web page, no HTML design file); renderers are frozen for visibility purposes, media pauses, background fetching stops, and the window title / taskbar thumbnail are blanked so tab titles are not visible in Alt+Tab previews. Clipboard can optionally be cleared on lock.
- **Unlock in < 1 second:** correct PIN / password / fingerprint returns the exact session — same tabs, same scroll, same forms. Lock must never reload a page or lose form data.
- **Per-profile lock:** Work, Personal, and Private profiles lock independently. Locking Work must not lock Personal if you only lock the Work window.

#### Unlock methods (local only — nothing leaves the device)

1. **PIN** — 4–6 digits, set on first lock use. Stored only as an Argon2id (or scrypt) salted hash in the OS keyring (Secret Service / libsecret / KWallet) — never in plaintext preferences.
2. **Master password** — reuse the password-manager vault password. If a master password exists, it always unlocks, even if the PIN is forgotten.
3. **Linux system authentication** — PAM / polkit prompt ("unlock with your system password"). Fingerprint via `fprintd` / libfprint is supported where available, as a convenience only — PIN/password fallback always remains.
4. **Rate limiting:** after 5 failed PIN attempts, fall back to master password / system auth; after 10, add a short delay. An optional "wipe session on 20 failed attempts" setting exists, clearly labelled, and is **off by default** — it must never surprise-delete work.

#### Settings / Shield Lock — behaviour

- A locked setting shows a lock icon. Changing it (raising/lowering the privacy level, disabling Shields, installing or removing an extension, changing the DoH resolver, disabling auto-lock) requires the PIN / master password.
- The lock itself can be locked: auto-lock timer and PIN cannot be disabled without authentication.
- This mirrors Chromium's managed-settings idea, but it is **user-controlled** — Prism does not push policies, and there is no account or admin server behind it.

#### Honest limits (state these in the UI, do not oversell)

- Browser Lock protects against casual access — someone looking over your shoulder, borrowing your laptop, or opening your window. It is **not** kernel-level security: a user with root / physical access to the disk, a forensic tool, or a compromised OS can still extract data. Locking protects the *session*, not the *disk*.
- Screenshots and screen-sharing of Prism windows are blocked while locked, but only within what Wayland/X11 allows; document the X11 limitation honestly.
- If the master password is forgotten and no system-auth fallback is available, the profile's locked data cannot be recovered. The first-run PIN flow must warn about this in plain language.

#### Acceptance criteria (Browser Lock)

- Lock engages in < 200 ms and unlock returns the identical session (tabs, scroll, forms intact).
- Locking one profile does not lock others; private windows lock on minimize.
- A locked browser shows no page content, no tab titles, and no media playback.
- PIN hash is never stored in plaintext; unlock works fully offline; no lock data is sent to any server.
- Disabling Shields or changing the privacy level while Settings Lock is on requires authentication.
- Lock/unlock recovery is tested: forgotten PIN → master password → system auth, with no data loss in the normal path.

---

## 8. First-Run Experience (the "wow" in 60 seconds)

1. Welcome screen: choose a preset (Simple / Balanced / Power) — with a live preview of each.
2. One slider: **"How private do you want to be?"** — Essential → Maximum, with a plain-language explanation of what each level changes.
3. **Import?** Detect installed browsers and offer one-click import (including Arc exports).
4. **"Your first shield"** — open a sample news page and show, live, the trackers blocked. This is the demo that sells the browser.
5. Done. No account, no email, no tour with 12 pages.

---

## 9. Branding

- **Name:** Prism.
- **Mark concept:** A triangular prism refracting a single light beam into a spectrum — representing light weight, facets (modules), and transparency. Colour palette: spectrum gradient on a deep-space background.
- **Taglines (pick one for launch):** *One browser. Infinite shapes. Maximum security.* / *Light, modular, and locked down.* / *Browse your way. Privately.*
- **Before launch, verify:** `prismbrowser.com` / `.org` / `.io` availability, trademark search (USPTO / EUIPO / Bangladesh DPTE), App Store / store-name conflicts, and the Linux package name `prism` (check Debian/Arch/AUR for collisions).

---

## 10. Linux Distribution Plan

| Channel | Priority | Notes |
|---|---|---|
| **AppImage** | P0 | Works everywhere, single file, ships first |
| **Debian / Ubuntu (.deb)** | P0 | Primary distro for most users; needs a maintainer + repo |
| **Fedora / RHEL (.rpm)** | P1 | COPR first, then Fedora review |
| **Arch (AUR)** | P1 | Community PKGBUILD, then official if adoption grows |
| **Flatpak** | P2 | Sandbox is a strength, but Chromium's own sandbox + Flatpak portals need testing; do not ship a broken Flatpak |
| **openSUSE** | P2 | OBS build service |

- **Wayland first:** test on GNOME (Mutter) and KDE Plasma (KWin) before X11. Handle fractional scaling, HDR, and input-method (IBus/Fcitx) correctly.
- **System integration:** `.desktop` file, MIME handlers, D-Bus activation, `xdg-settings` default-browser prompt, polkit-free install, no root-required runtime.
- **AppArmor / SELinux:** ship profiles for Ubuntu/Fedora; document how to run under strict confinement.
- **Offline install:** filter lists and the default blocklists ship in the package; first launch works with no network.
- **Localization:** English + Bangla (bn) UI in Phase 2; `gettext` strings from day one.

---

## 11. Roadmap

### Phase 0 — Foundation (Weeks 1–3)
- Chromium tag locked, ungoogled patch set applied, Prism patch series started.
- Build script builds and launches on Ubuntu 24.04 (Wayland) + Fedora.
- Repo, CI, issue templates, contribution guide.
- Brand: logo v1, colour system, domain/trademark check started.

### Phase 1 — Core MVP (Weeks 4–10)
- Tabs (vertical/horizontal, groups, stacks, workspaces, split view, hibernation).
- Toolbar layout editor, themes, presets, Quick Commands.
- Import tool (Chrome/Firefox/Brave/Edge + Arc exports).
- Password manager, bookmarks/history/downloads, PDF viewer.
- **Built-in Browser Lock:** instant lock + auto-lock + per-profile lock, PIN unlock, master-password and PAM/system-auth unlock, Settings/Shield Lock. Lock screen is a native Chromium Views overlay (no standalone HTML design).

### Phase 2 — Shield & Performance (Weeks 11–16)
- Prism Shield: filter engine, privacy levels, fingerprint randomization, HTTPS-only, DoH, WebRTC protection, containers, privacy dashboard.
- Manifest V2 extension support + Prism extension store (signed packages).
- RAM/CPU dashboard, Lite Mode, Data Saver.
- Performance budget gates in CI (installer size, 15-tab RAM test).
- Browser Lock hardening: `fprintd` fingerprint unlock, suspend/lid-close hooks on GNOME and KDE, lock-state tests in CI.

### Phase 3 — Modules & Customization (Weeks 17–22)
- Module registry + store (Translator, Reader, Notes, PiP modules).
- Per-site CSS, mouse gestures, scheduled themes, dark-mode-for-all-sites.
- Bangla (bn) UI, accessibility pass (screen reader, keyboard-only use).
- Beta programme: Nightly → Beta channels, crash reporting (opt-in).

### Phase 4 — Public Beta (Weeks 23–28)
- Packages: AppImage + .deb + .rpm + AUR. Flatpak evaluation.
- Beta hardening: security review, upstream patch audit, distro packaging reviews, Browser Lock lock-out / recovery testing (forgotten PIN, biometric failure, suspend/resume).
- Docs site: getting started, privacy explanation, migration guides (from Arc first).
- Community: Discord/Matrix, changelog, release notes in plain language.

### Phase 5 — v1.0 Linux (Weeks 29–34)
- Freeze features. Fix crashes, improve startup and hibernation restore.
- Performance certification: publish the 15-tab RAM comparison honestly.
- Launch: security audit summary, privacy report, "switch from Arc/Chrome in 5 minutes" guide.

### After 1.0 (12-month horizon)
- Phase 6: AI Assistant module (local-first, BYO model), E2EE sync, VPN module.
- Phase 7: Android (Linux-first does not mean Linux-only forever).
- Ongoing: 2-week Chromium security sync, filter-list updates daily, module SDK for third parties.

---

## 12. Success Metrics

| Metric | v1.0 target |
|---|---|
| Installer size | < 120 MB |
| 15-tab RAM (mixed test) | ≤ 3.5 GB |
| Startup to first paint (SSD) | < 1.0 s |
| Crash-free sessions | > 99.5% |
| Trackers blocked on top 100 sites | > 90% by default |
| Fingerprint uniqueness (EFF test) | Non-unique / randomized |
| Import completion rate | > 60% of first-run users who choose import |
| Weekly active users (12 months) | 100k+ (stretch: 500k) |
| Upstream security lag | < 14 days, always |
| Browser Lock engages | < 200 ms |
| Browser Lock unlock (correct PIN) | < 1.0 s, session fully restored |
| Lock-out / recovery test pass rate | 100% in Beta (no data loss on normal recovery) |

---

## 13. Risks & Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Chromium upstream breaks patch series | High | Numbered patches, automated sync, small team of patch reviewers |
| Manifest V3 pressure from Google | Medium | Host MV2 store like Brave; keep full uBlock Origin working |
| Security patch lag (Thorium's failure mode) | High | Public "security lag" dashboard; 2-week sync is a launch commitment |
| "Prism" name / trademark conflict | High | Check before investing in brand; have fallback: Prism Browser / PrismOS naming |
| Widevine DRM blocks Netflix/Spotify | Medium | Document honestly; evaluate in Beta; never silently break |
| Flatpak sandbox breaks Chromium sandbox | Medium | Ship Flatpak only after portal testing passes |
| Module store becomes attack surface | High | Signed modules, per-module permissions, no background process by default |
| Scope creep into "everything browser" | High | Non-goals in §7.6 are binding; modules keep core small |
| Browser Lock locks the user out | High | Master-password + system-auth fallback always available; PIN recovery tested in Beta; wipe-on-failure off by default |
| Solo-maintainer burnout | High | Open source from day one, documented patch flow, "good first issue" queue |

---

## 14. Open Decisions (to confirm before Phase 1)

1. **Hosting / code forge:** GitHub (discovery) vs Forgejo/Codeberg (decentralized)? Recommendation: GitHub for launch, mirror elsewhere.
2. **Filter-list defaults:** EasyList + EasyPrivacy + uBlock Origin lists — confirm, and decide on aggressive vs standard mode as default. Recommendation: standard default, aggressive one click away.
3. **DoH default resolver:** Recommendation: user-pickable, default to a privacy-respecting public resolver with a clear explanation, never a hard-coded Prism server.
4. **Widevine:** Ship or not in 1.0? Decision needed in Beta.
5. **AI module models:** Local-only (Ollama / llama.cpp) vs BYO API key? Recommendation: local-first, no cloud by default.
6. **Browser Lock unlock default:** PIN only, or PIN + master password, or system auth first? Recommendation: PIN for daily use, master password + PAM always available as fallback. Fingerprint (`fprintd`) is a convenience layer in Phase 2, never the only method.

---

## Sources used for market claims

- Browser market share (StatCounter, Nov 2026): https://www.findmybrowser.com/most-popular-browsers
- Opera State of Browser Choice (925 US adults): https://www.opera.com/research/state-of-browser-choice/part-1
- Lightweight browser RAM tests (15 tabs): https://www.makeuseof.com/lightweight-browsers-faster-than-chrome/
- Privacy browser comparison & Manifest V3 / uBlock Origin: https://www.highspeedoptions.com/resources/insights/best-web-browsers-privacy
- Proton privacy browser review: https://proton.me/blog/best-browser-for-privacy
- Arc sunset (22 Dec 2026): https://techcrunch.com/2026/10/22/arc-browser-sunsets-december-22-as-the-browser-company-doubles-down-on-dia/
- Tab management comparison (split view / vertical tabs): https://thetabextension.com/blog/best-browsers-tab-management-2026
- Vivaldi customization: https://supasidebar.com/blog/opera-vs-vivaldi-2026

---

*Next step: approve this spec, then Phase 0 — lock the Chromium tag, build Prism on Ubuntu 24.04, and ship the first "hello, Prism" build.*
