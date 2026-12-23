# Browser Lock — Implementation Spec (Rust)

Implementation of §7.7 of the MVP spec, on the Rust stack. Built into the
host — no extension, no module, no separate app.

## Behaviour contract

| Requirement | Target | Status |
|---|---|---|
| Lock engagement | < 200 ms, all windows at once | ✅ visibility toggles + overlay show |
| Unlock (correct PIN) | < 1.0 s, session byte-identical | ✅ nothing reloads; visibility restore |
| While locked | No page content, no tab titles, no media | ✅ overlay + hidden webviews + title blank + media pause |
| Key recovery | PIN → master password → system auth | ⏳ PIN live; providers plumbed, Phase 1 |
| Data | Argon2id hash only, keyring, offline | ✅ |
| Per-profile | Locking one profile never locks another | ⏳ Phase 1 (single profile today) |
| Auto-lock | idle (15 min default) + suspend + screen lock | ✅ idle + suspend; screen-lock signal Phase 1 |

## Components

### `crates/prism-lock` (pure, unit-tested)
- `CredentialHash` — Argon2id (m=19 MiB, t=2, p=1), random 16-byte salt,
  PHC string, constant-time verify.
- `RateLimiter` — 5 failures → PIN path disabled; 10 → 30 s cooldown;
  20 → optional wipe (off by default). Cooldown enforced by
  `begin_attempt` before any hash work happens.
- `LockStateMachine` — `Unlocked → Locked → Unlocked`, reason-preserving
  re-locks.
- `validate_pin` — 4–6 digits, rejects trivially-guessable PINs.
- `AutoLockPolicy` — minutes (0=off), private-window lock, wipe flag.

### `host/src/lockui.rs` (choreography)
- `engage()` — media pause (JS over every tab), hide all content webviews +
  chrome, show the full-window `prism://lock` overlay, blank the window
  title, machine lock. Re-lock keeps the original reason (spec).
- `attempt_unlock()` — worker thread (argon2 off the UI thread), cooldown
  gate, verify, release or fail-with-stage. The wipe path clears *open
  tabs only* — never passwords, history or profile data.
- `release()` — restore visibility exactly (chrome + active tab), hide
  overlay, restore title, reset limiter.
- Autolock thread — 10 s poll against the desktop session idle time
  (GNOME Mutter `IdleMonitor`, then freedesktop `ScreenSaver`), threshold
  from settings; stays off when neither interface answers.
- login1 thread — `org.freedesktop.login1` `PrepareForSleep` via zbus;
  parses `(start: bool)`, locks on sleep (and on parse failure — the safe
  side).

### `host/src/state.rs` (storage)
- PIN hash JSON in the **OS keyring** (`com.prism.Browser` /
  `session-pin`, Secret Service via `keyring` crate). Missing keyring =
  "no PIN set", never a startup failure.
- `settings.json` — autolock policy, shield flags, Settings Lock flag.

### Settings (Shield) Lock
`require_settings_unlocked` gates `shield.configure`, `lock.configure`,
`lock.set-pin`, `lock.clear-pin`: with the flag on, the caller must carry
the current PIN inline. The chrome's settings page collects it in a small
dialog — the same pattern Chromium uses for managed settings, but the
"policy holder" is the user's own secret.

## Honest limits (also in the UI)

- Session lock, not disk lock. Root/physical access defeats it.
- Screenshot prevention is best-effort and desktop-dependent; the window
  title and taskbar previews are blanked, but X11 compositors may still
  capture content. Wayland is stricter.
- Forgotten PIN + no fallback = unrecoverable; the first-run PIN flow says
  this in plain language (lock.html + settings.html).
- Media pause is best-effort (worker-audio pages); hiding the webview
  stops rendering regardless.

## Acceptance tests (CI gates)

- `prism-lock` unit tests: hash roundtrip + vectors, limiter stages,
  state machine, policy.
- `pages.rs` test: token injection + escaping (a token cannot break out of
  the bootstrap script), 404 handling.
- Manual gates for Beta: lock < 200 ms on 4 GB hardware, unlock < 1 s with
  50+ tabs, forgotten-PIN recovery drill, suspend/resume lock drill on
  GNOME + KDE.
