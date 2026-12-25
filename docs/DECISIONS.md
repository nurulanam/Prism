# Decision Log

## D-001 — Engine: Chromium fork → Rust + RattleKit + OS webview

**Date:** 2026-12-23 · **Status:** accepted (owner decision)
**Supersedes:** SPEC.md §5 ("Chromium base — FINAL")

The owner directed a pivot: *"do with rust and rattle instead of c++ and
need very lightweight browser."*

**What changed**
- Engine: no Chromium/Blink fork. Prism renders in the **OS webview**
  (WebKitGTK 4.1 on Linux) via RattleKit (wry/tao). Compatibility: WebKit
  renders the web; site-compat risk shifts from "same as Chrome" to "same
  as GNOME Web" — accepted deliberately for weight.
- UI: chrome and prism:// pages are HTML/CSS (the spec's "native Views C++"
  requirement dies with the C++ base); the lock overlay remains a
  **separate webview overlay** — still not a page you can navigate to.
- Patch discipline: the spec's "numbered patch series only" rule survives,
  applied to the vendored framework (`framework/patches/`) instead of the
  Chromium tree.
- Distribution: unchanged priorities (AppImage + .deb P0). No ~100 GB build
  tree; CI builds in minutes instead of hours.

**Kept from the spec**
- Product principles, personas, MVP scope (§7), first-run flow, branding,
  roadmap phases, success metrics (re-baselined for weight), Browser Lock
  behaviour contract (§7.7), honest-limits language.

**Consequences / risks**
- WebKit engine share is small — some web-app edge cases will differ from
  Chrome. Mitigation: track WebKitGTK releases; the distro ships engine
  security fixes (no rebase treadmill).
- RattleKit is 0.0.1 ("APIs change without notice"). Mitigation: pinned
  SHA + patch series + CI integrity check; API gaps handled as small,
  upstreamable patches (0001/0002 landed; accelerators as 0003 candidate).
- Manifest V2/uBlock story from the spec does not apply to WebKit;
  blocking is built-in (Shield) instead — arguably better aligned with the
  "light first" principle.

## D-002 — Lock unlock methods: PIN first, fallbacks Phase 1

**Date:** 2026-12-23 · **Status:** accepted
PIN (Argon2id, keyring-backed) is the only live unlock method in Phase 0.
Master-password and system-auth providers are plumbed (enum, dispatcher,
UI copy) and honestly report "not available in this build". The spec's
recommendation (PIN daily, master password + PAM always available) stands
for Phase 1; fingerprint via fprintd stays a convenience layer (Phase 2).

## D-003 — Blocking scope in Phase 0: navigation-level

**Date:** 2026-12-23 · **Status:** accepted
MVP blocks at the navigation/new-window layer with an embedded offline
list. Sub-resource/scriptlet blocking (the full ad-block experience) lands
in Phase 2 via `WebKitUserContentFilterStore`. The dashboard and the docs
say so explicitly — no overselling (spec principle 2).

## D-004 — prism:// pages get a token-gated mini-bridge

**Date:** 2026-12-23 · **Status:** accepted
Fetched web pages get **no IPC at all**. Prism's own pages (newtab, shield,
settings, lock) call host commands through a per-webview random token the
prism:// protocol handler injects; responses evaluate only while the
webview is still on prism://. This keeps the RattleKit capability model
(chrome = capability file) and adds a second lock on every page surface.

## D-005 — no AppArmor profile in the .deb (0.1.1)

**Date:** 2026-12-23 · **Status:** accepted (supersedes the 0.1.0 profile)
0.1.0 shipped a hand-written profile for `/opt/prism-browser/prism`. WebKitGTK
is a multi-process web engine: it execs `WebKitWebProcess`,
`WebKitNetworkProcess` and bubblewrap-sandboxed children, and the profile had
no exec rules for any of them. AppArmor's dpkg trigger loads profiles at
install time, so on AppArmor systems the packaged browser was silently
confined into a blank window — maximum-security theater that broke the app.
A profile we cannot test per release is worse than none; Prism now ships
unconfined (the norm for distro-packaged browsers without a maintained
profile). Revisit in Phase 2 with WebKit's documented abstractions, tested
on real installs before shipping.

## D-006 — WebKitGTK rendering workarounds ship as defaults

**Date:** 2026-12-23 · **Status:** accepted
WebKitGTK still has the blank-window GPU bug class (DMABUF renderer /
accelerated compositing; VMs, NVIDIA, and the Ubuntu 22.04 2.40 series). The
host sets `WEBKIT_DISABLE_DMABUF_RENDERER=1` and
`WEBKIT_DISABLE_COMPOSITING_MODE=1` before GTK init unless the user already
set them (`=0` opts back into GPU rendering). Correctness beats compositing
performance for 0.1.x; the escape hatch keeps it user-controllable.

## D-007 — the app-shell webview must render immediately; no inline boot scripts

**Date:** 2026-12-23 · **Status:** accepted (fixes the blank window of 0.1.0/0.1.1)
Two defects produced a fully blank window on real desktops while every
static preview and unit test passed:

1. Patch 0001 added `expand`/`visible` to `WebviewAttributes` with
   `derive(Default)` (`false`/`false`) — correct for content webviews the
   browser creates hidden and shows itself, fatal for the config window's
   webview, which app.rs built with `..Default::default()`. The shell was
   invisible and zero-height, and the only code that could show it
   (`browser.init`) lived *in* it. Patch 0003 builds config-window webviews
   `expand: true, visible: true` (upstream wry parity: every webview it
   builds is shown and packed expand+fill). Rule: an attribute default for
   hidden webviews must never leak to the app shell.
2. The chrome's 257-line boot script was an inline `<script>`. The runtime
   serves HTML with the builtin strict CSP (`script-src 'self'`), so the
   script never executed in the packaged app — the static preview (no CSP)
   hid this. The boot script now ships as `ui/prism-chrome.js`. Rule: the
   chrome page carries no inline scripts; prism:// pages are served by
   pages.rs without a CSP header today, so their inline scripts run, but
   new chrome-surface code goes through external files.

## D-008 — one registered command: the chrome calls prism_invoke{cmd, payload}

**Date:** 2026-12-23 · **Status:** accepted (fixes "UI renders, nothing responds")
RattleKit resolves `window.rattlekit.invoke(command, payload)` against the
registered `#[command]` functions and maps the payload object's fields onto
the command's arguments (one field per argument). Prism registers exactly
one command — `prism_invoke(cmd, payload)` — that fans out to the shared
dispatcher shared with the prism:// page bridge. The chrome must therefore
invoke `"prism_invoke"` carrying `{cmd: <dispatcher key>, payload: {...}}`;
passing the dispatcher key (`"browser.init"`) as the command name fails
with "unknown command" on every call, which the boot script's silent catch
hid as a dead-but-rendering UI. prism:// pages are unaffected: they speak
the token-gated page-bridge envelope straight to their IPC handler, not
the command registry. Rule: host failures log on stderr
(`[prism] command ... failed`), page failures log on the console — never a
silent catch.

## D-009 — ACL permissions are `allow-` + the command name verbatim

**Date:** 2026-12-23 · **Status:** accepted (fixes "command not found" on every chrome command)
`Acl::resolve` compares the envelope's command string verbatim against the
capability's permission set, and `Permission` parsing keeps the text after
`allow-` verbatim too (`allow-prism-invoke` ≠ command `prism_invoke`).
0.1.0 shipped the hyphenated form, so every chrome invoke was ACL-denied
with `InvokeError::CommandNotFound` — deliberately indistinguishable from
an unknown command, and therefore invisible until 0.1.4's on-screen toasts
made the error string visible in the field. The capability now grants
`allow-prism_invoke`. Rule: capability permissions mirror the Rust command
identifier exactly (underscores included); when adding a command, grep
`capabilities/` for its literal name.

## D-010 — Windows via WebView2 layout patch, not a fork

**Date:** 2026-12-23 · **Status:** accepted (experimental)
Windows support is one framework patch (0004), the same shape as the Linux
browser patches: WebView2 has no GtkBox packing and no custom schemes, so
the runtime now records per-webview packing and lays webviews out with
`set_bounds` (chrome strip stacks from the top, content fills the rest,
re-applied on resize), applies `visible` at creation off-Linux, and
translates canonical `{scheme}://localhost` URLs to/from wry's
`http(s)://{scheme}.localhost` workaround form on navigate/url-query (wry
rewrites only the initial build URL; the app-facing checks stay canonical).
Trust surface unchanged: `app_origins()` already returns the Windows form,
page tokens ride init scripts on any platform, and the request handler sees
reverted canonical URIs. Host: %APPDATA% profile dir, keyring
windows-native feature, D-Bus auto-lock threads gated to Linux. The exe is
published as an explicit `experimental` zip until it has survived real
installs.
