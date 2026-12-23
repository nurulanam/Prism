//! Prism Browser Lock core.
//!
//! Everything here is pure logic — no windowing, no I/O — so it is fully
//! unit-testable and the host (`host/`) wires it to webviews and keyrings.
//! Behaviour contract: `docs/BROWSER_LOCK.md` (§7.7 of the MVP spec).
//!
//! Honest limits, restated in the UI: Browser Lock protects the *session*,
//! not the disk. Root or physical access defeats it. If the PIN is forgotten
//! and no master password / system-auth fallback exists, there is no
//! recovery — the first-run PIN flow must say so in plain language.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// Why the lock engaged. The unlock screen says so in plain language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockReason {
    /// The user pressed the lock button or `Ctrl+Shift+L`.
    User,
    /// The auto-lock idle timer fired.
    Idle,
    /// The system went to sleep (`org.freedesktop.login1 PrepareForSleep`).
    Sleep,
    /// The desktop session was locked.
    ScreenLock,
}

impl LockReason {
    /// Plain-language copy for the lock screen.
    pub fn message(self) -> &'static str {
        match self {
            LockReason::User => "Locked by you.",
            LockReason::Idle => "Locked automatically after a period of inactivity.",
            LockReason::Sleep => "Locked when your computer went to sleep.",
            LockReason::ScreenLock => "Locked when your desktop session locked.",
        }
    }
}

/// Lock state, one-way: `Unlocked -> Locked -> Unlocked`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockState {
    Unlocked,
    Locked,
}

/// What unlocks the browser. Order defines the fallback chain on the lock
/// screen: PIN first, then master password, then Linux system auth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlockMethod {
    Pin,
    MasterPassword,
    SystemAuth,
}

/// Auto-lock configuration, persisted by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoLockPolicy {
    /// Idle minutes before auto-lock; `0` disables. Spec default: 15.
    pub minutes: u16,
    /// Lock when a private window is minimized or loses focus.
    pub lock_private_on_minimize: bool,
    /// Optional wipe-after-20-failed-attempts. **Off by default** — it must
    /// never surprise-delete work (spec §7.7).
    pub wipe_on_repeated_failure: bool,
}

impl Default for AutoLockPolicy {
    fn default() -> Self {
        Self {
            minutes: 15,
            lock_private_on_minimize: true,
            wipe_on_repeated_failure: false,
        }
    }
}

impl AutoLockPolicy {
    pub fn is_idle_lock_enabled(&self) -> bool {
        self.minutes > 0
    }

    pub fn idle_threshold(&self) -> Duration {
        Duration::from_secs(u64::from(self.minutes) * 60)
    }
}

/// A salted Argon2id hash of a credential, as it lives in the OS keyring.
/// Never plaintext, never in preferences (spec §7.7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialHash {
    /// Argon2 PHC string: `$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>`.
    pub phc: String,
}

impl CredentialHash {
    /// Hashes `secret` with Argon2id (m=19 MiB, t=2, p=1 — calibrated to be
    /// ~100–300 ms on low-end 4 GB hardware, per the spec's low-end target).
    pub fn new(secret: &str) -> Result<Self, HashError> {
        let mut salt_bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut salt_bytes);
        let salt = SaltString::encode_b64(&salt_bytes)
            .map_err(|error| HashError::Salt(error.to_string()))?;
        let argon = Argon2::default();
        let phc = argon
            .hash_password(secret.as_bytes(), &salt)
            .map_err(|error| HashError::Hash(error.to_string()))?
            .to_string();
        Ok(Self { phc })
    }

    /// Constant-time verification of `secret` against this hash.
    pub fn verify(&self, secret: &str) -> bool {
        let parsed = match PasswordHash::new(&self.phc) {
            Ok(parsed) => parsed,
            Err(_) => return false,
        };
        Argon2::default()
            .verify_password(secret.as_bytes(), &parsed)
            .is_ok()
    }
}

/// Hashing failures, for the host to surface.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HashError {
    #[error("salt encoding failed: {0}")]
    Salt(String),
    #[error("hashing failed: {0}")]
    Hash(String),
}

/// Rate limiting after failed unlock attempts (spec §7.7):
/// - 5 failures: PIN path disabled, master password / system auth offered;
/// - 10 failures: a 30 s delay between attempts;
/// - 20 failures (optional, off by default): the host wipes the session.
#[derive(Debug, Default)]
pub struct RateLimiter {
    failed_attempts: u32,
    /// Set when the current attempt started, for the 10+ delay.
    attempt_started: Option<Instant>,
    wipe_enabled: bool,
}

/// Outcome of a failed attempt, driving the lock screen copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureOutcome {
    /// PIN still allowed next attempt.
    Retry,
    /// 5 failures reached: PIN disabled, offer master password / system auth.
    PinDisabled,
    /// 10+ failures: wait `Duration` before the next attempt.
    Wait(Duration),
    /// 20 failures and the wipe policy is on: the host wipes the session.
    Wipe,
}

impl RateLimiter {
    pub fn new(wipe_enabled: bool) -> Self {
        Self {
            wipe_enabled,
            ..Self::default()
        }
    }

    pub fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Whether the PIN path may still be tried.
    pub fn pin_allowed(&self) -> bool {
        self.failed_attempts < 5
    }

    /// Call before an unlock attempt; returns `Err(delay)` while cooling down.
    pub fn begin_attempt(&mut self) -> Result<(), Duration> {
        if self.failed_attempts >= 10 {
            if let Some(started) = self.attempt_started {
                let cooldown = Duration::from_secs(30);
                let elapsed = started.elapsed();
                if elapsed < cooldown {
                    return Err(cooldown - elapsed);
                }
            }
        }
        self.attempt_started = Some(Instant::now());
        Ok(())
    }

    /// Records a failure and reports what the lock screen should do.
    pub fn record_failure(&mut self) -> FailureOutcome {
        self.failed_attempts += 1;
        match self.failed_attempts {
            n if n >= 20 && self.wipe_enabled => FailureOutcome::Wipe,
            n if n >= 10 => FailureOutcome::Wait(Duration::from_secs(30)),
            n if n == 5 => FailureOutcome::PinDisabled,
            _ => FailureOutcome::Retry,
        }
    }

    /// Records a success: counters reset.
    pub fn record_success(&mut self) {
        self.failed_attempts = 0;
        self.attempt_started = None;
    }
}

/// The lock state machine the host drives. Pure transitions, no I/O.
#[derive(Debug)]
pub struct LockStateMachine {
    state: LockState,
    reason: Option<LockReason>,
}

impl Default for LockStateMachine {
    fn default() -> Self {
        Self {
            state: LockState::Unlocked,
            reason: None,
        }
    }
}

impl LockStateMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> LockState {
        self.state
    }

    pub fn reason(&self) -> Option<LockReason> {
        self.reason
    }

    /// Engages the lock. Locking an already-locked browser is a no-op and
    /// does not overwrite the original reason (spec: partial locks keep
    /// theirs).
    pub fn lock(&mut self, reason: LockReason) -> bool {
        if self.state == LockState::Locked {
            return false;
        }
        self.state = LockState::Locked;
        self.reason = Some(reason);
        true
    }

    /// Releases the lock on a successful unlock.
    pub fn unlock(&mut self) -> bool {
        if self.state == LockState::Unlocked {
            return false;
        }
        self.state = LockState::Unlocked;
        self.reason = None;
        true
    }
}

/// Validates a PIN the first-run flow proposes: 4–6 digits (spec §7.7).
pub fn validate_pin(pin: &str) -> Result<(), &'static str> {
    if pin.is_empty() {
        return Err("Enter a PIN.");
    }
    if !pin.chars().all(|c| c.is_ascii_digit()) {
        return Err("A PIN is digits only.");
    }
    if pin.len() < 4 || pin.len() > 6 {
        return Err("A PIN is 4 to 6 digits.");
    }
    if pin.chars().all(|c| c == pin.chars().next().unwrap_or('0')) {
        return Err("That PIN is too easy to guess.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_hash_roundtrip() {
        let hash = CredentialHash::new("4321").unwrap();
        assert!(hash.verify("4321"));
        assert!(!hash.verify("1234"));
        assert!(!hash.verify(""));
        // PHC format is Argon2id with a random salt.
        assert!(hash.phc.starts_with("$argon2id$"));
        assert_ne!(hash.phc, CredentialHash::new("4321").unwrap().phc);
    }

    #[test]
    fn pin_validation() {
        assert!(validate_pin("1234").is_ok());
        assert!(validate_pin("902105").is_ok());
        assert!(validate_pin("123").is_err());
        assert!(validate_pin("1234567").is_err());
        assert!(validate_pin("12a4").is_err());
        assert!(validate_pin("1111").is_err());
    }

    #[test]
    fn rate_limiter_stages() {
        let mut limiter = RateLimiter::new(false);
        for _ in 0..4 {
            limiter.begin_attempt().unwrap();
            assert_eq!(limiter.record_failure(), FailureOutcome::Retry);
        }
        limiter.begin_attempt().unwrap();
        assert_eq!(limiter.record_failure(), FailureOutcome::PinDisabled);
        assert!(!limiter.pin_allowed());
        // Success resets everything.
        limiter.record_success();
        assert!(limiter.pin_allowed());
        assert_eq!(limiter.failed_attempts(), 0);
    }

    #[test]
    fn rate_limiter_cooldown_then_wipe() {
        let mut limiter = RateLimiter::new(true);
        for _ in 0..10 {
            limiter.begin_attempt().unwrap();
            limiter.record_failure();
        }
        // 11th attempt inside the cooldown.
        assert!(limiter.begin_attempt().is_err());
        assert_eq!(limiter.record_failure(), FailureOutcome::Wait(Duration::from_secs(30)));
        for _ in 0..9 {
            limiter.record_failure();
        }
        assert_eq!(limiter.record_failure(), FailureOutcome::Wipe);
    }

    #[test]
    fn state_machine_transitions() {
        let mut sm = LockStateMachine::new();
        assert_eq!(sm.state(), LockState::Unlocked);
        assert!(sm.lock(LockReason::Idle));
        assert_eq!(sm.state(), LockState::Locked);
        assert_eq!(sm.reason(), Some(LockReason::Idle));
        // Re-lock keeps the original reason.
        assert!(!sm.lock(LockReason::User));
        assert_eq!(sm.reason(), Some(LockReason::Idle));
        assert!(sm.unlock());
        assert_eq!(sm.state(), LockState::Unlocked);
        assert!(!sm.unlock());
    }

    #[test]
    fn auto_lock_policy() {
        let policy = AutoLockPolicy::default();
        assert!(policy.is_idle_lock_enabled());
        assert_eq!(policy.idle_threshold(), Duration::from_secs(900));
        let off = AutoLockPolicy {
            minutes: 0,
            ..policy
        };
        assert!(!off.is_idle_lock_enabled());
    }
}
