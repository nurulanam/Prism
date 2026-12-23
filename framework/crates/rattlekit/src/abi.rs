//! C ABI surface exported by the app backend (`abi/rattlekit.h`).
//!
//! The host declares the backend's exports as `extern "C"` only on Linux with
//! the `backend` feature. Everywhere else the same API compiles to stubs that
//! return [`AbiError::Unsupported`], so the workspace builds without a backend.

#[cfg(all(target_os = "linux", feature = "backend"))]
use crate::error::Error;
use crate::ipc::{CommandHandler, Invoke, InvokeError, InvokeResponse};
use std::ffi::{c_char, c_int, c_void};
#[cfg(all(target_os = "linux", feature = "backend"))]
use std::sync::OnceLock;

/// ABI version this host is built against (`RATTLEKIT_ABI_VERSION` in abi/rattlekit.h).
pub const RATTLEKIT_ABI_VERSION: u32 = 1;
/// Success return code.
pub const RATTLEKIT_OK: c_int = 0;
/// Generic backend error.
pub const RATTLEKIT_ERR: c_int = 1;
/// Output buffer too small; `out_len` holds the required size.
pub const RATTLEKIT_BUFFER_TOO_SMALL: c_int = 2;

/// Mirror of `rattlekit_host` in abi/rattlekit.h: callbacks the host gives the app.
#[repr(C)]
pub struct RattleKitHost {
    pub user: *mut c_void,
    pub emit:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, usize, *const u8, usize) -> c_int>,
    pub abi_version: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
}

/// Errors crossing the ABI boundary.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AbiError {
    #[error("backend returned error code {0}")]
    Backend(c_int),
    #[error("output buffer too small: needed {needed} bytes, capacity {capacity}")]
    BufferTooSmall { needed: usize, capacity: usize },
    #[error("no Rattle backend on this platform")]
    Unsupported,
}

/// Receiver for events the backend emits towards the webview.
type EventSink = Box<dyn Fn(&str, &[u8]) + Send + Sync>;
type SharedEventSink = std::sync::Arc<dyn Fn(&str, &[u8]) + Send + Sync>;

static EVENT_SINK: std::sync::RwLock<Option<SharedEventSink>> = std::sync::RwLock::new(None);

/// Installs the event sink the host's `emit` callback forwards to,
/// replacing any earlier one: a process that runs a second app must not
/// keep forwarding to the first one's sink.
pub fn set_event_sink(sink: EventSink) {
    *EVENT_SINK
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(std::sync::Arc::from(sink));
}

/// The current sink, cloned out so no lock is held while it runs.
#[cfg_attr(not(all(target_os = "linux", feature = "backend")), allow(dead_code))]
fn event_sink() -> Option<SharedEventSink> {
    EVENT_SINK
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[cfg(all(target_os = "linux", feature = "backend"))]
extern "C" {
    fn rattlekit_app_init(host: *const RattleKitHost) -> c_int;
    fn rattlekit_app_shutdown();
    fn rattlekit_dispatch(
        command: *const c_char,
        command_len: usize,
        payload: *const u8,
        payload_len: usize,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
}

#[cfg(all(target_os = "linux", feature = "backend"))]
static INIT: OnceLock<c_int> = OnceLock::new();

/// Set by the first [`Backend::shutdown`]: `Backend` is `Copy`, so shutdown
/// is once per process, and no dispatch may reach the library after it.
#[cfg(all(target_os = "linux", feature = "backend"))]
static SHUTDOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Serialises dispatch against shutdown. A dispatch holds the read guard for
/// the whole backend call; shutdown takes the write guard and sets `SHUTDOWN`,
/// so no call can enter the library while it is shutting down and none can
/// start once the write guard is released.
#[cfg(all(target_os = "linux", feature = "backend"))]
static LIFECYCLE: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Host `emit` callback: copies the event and payload, then forwards to the sink.
///
/// # Safety
/// `event` must be valid for reads of `event_len` bytes and `payload` for
/// `payload_len` bytes; both may be null only when their length is zero.
#[cfg(all(target_os = "linux", feature = "backend"))]
unsafe extern "C" fn host_emit(
    _user: *mut c_void,
    event: *const c_char,
    event_len: usize,
    payload: *const u8,
    payload_len: usize,
) -> c_int {
    // `from_raw_parts` requires a slice no larger than `isize::MAX` and a
    // non-null pointer when the length is non-zero.
    if event_len > isize::MAX as usize
        || payload_len > isize::MAX as usize
        || (event_len > 0 && event.is_null())
        || (payload_len > 0 && payload.is_null())
    {
        return RATTLEKIT_ERR;
    }
    // SAFETY: the caller guarantees both pointers are valid for their lengths
    // (abi/rattlekit.h), and `from_raw_parts` is never called with a null pointer.
    let (event, payload) = unsafe {
        (
            if event_len == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(event.cast::<u8>(), event_len)
            },
            if payload_len == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(payload, payload_len)
            },
        )
    };
    let Ok(event) = std::str::from_utf8(event) else {
        return RATTLEKIT_ERR;
    };
    let sink = event_sink();
    let handled = sink.is_some();
    if let Some(sink) = sink {
        sink(event, payload);
    }
    // Also reach the webview when the app runtime installed an emitter. The
    // header promises 0 on success, so a webview failure is reported, not
    // swallowed; invalid JSON still delivers as null but is not an error.
    // With no emitter there is nothing more to deliver: the sink handled the
    // event, so that is a success, not a failure a backend would treat as fatal.
    let payload = serde_json::from_slice(payload).unwrap_or(serde_json::Value::Null);
    match crate::event::emit_to_frontend(event, payload) {
        Ok(()) => RATTLEKIT_OK,
        Err(Error::Ipc(_)) if handled && crate::event::emitter().is_none() => RATTLEKIT_OK,
        Err(_) => RATTLEKIT_ERR,
    }
}

/// Host `abi_version` callback.
///
/// # Safety
/// No pointer is dereferenced; `_user` is opaque host data.
#[cfg(all(target_os = "linux", feature = "backend"))]
unsafe extern "C" fn host_abi_version(_user: *mut c_void) -> u32 {
    RATTLEKIT_ABI_VERSION
}

/// Safe handle over the app backend.
#[derive(Debug, Clone, Copy)]
pub struct Backend {
    #[cfg(all(target_os = "linux", feature = "backend"))]
    init_code: c_int,
}

impl Default for Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend {
    /// Links against the backend, initialising it once per process.
    ///
    /// An init failure is recorded and returned by the next [`dispatch`](Self::dispatch).
    pub fn new() -> Backend {
        #[cfg(all(target_os = "linux", feature = "backend"))]
        {
            let init_code = *INIT.get_or_init(|| {
                // The host struct must outlive the app, so it is leaked.
                let host = Box::leak(Box::new(RattleKitHost {
                    user: std::ptr::null_mut(),
                    emit: Some(host_emit),
                    abi_version: Some(host_abi_version),
                }));
                // SAFETY: `host` is a valid, process-lived `rattlekit_host` matching
                // abi/rattlekit.h, and this runs once thanks to the `OnceLock`.
                unsafe { rattlekit_app_init(host) }
            });
            Backend { init_code }
        }
        #[cfg(not(all(target_os = "linux", feature = "backend")))]
        {
            Backend {}
        }
    }

    /// Sends one command to the backend and returns its response bytes.
    ///
    /// Without a linked backend this returns [`AbiError::Unsupported`]; the IPC
    /// layer turns that into the `{"error":"no backend linked"}` response.
    pub fn dispatch(&self, command: &str, payload: &[u8]) -> Result<Vec<u8>, AbiError> {
        #[cfg(all(target_os = "linux", feature = "backend"))]
        {
            if self.init_code != RATTLEKIT_OK {
                return Err(AbiError::Backend(self.init_code));
            }
            // Held across the backend call: shutdown takes the write guard
            // before it calls into the library, so this call is either wholly
            // before shutdown or refused below.
            let _running = LIFECYCLE
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if SHUTDOWN.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AbiError::Unsupported);
            }
            dispatch_two_phase(|out, out_len| {
                // SAFETY: `command` and `payload` are borrowed for the whole call,
                // `out` is a live mutable slice of `out.len()` bytes, and `out_len`
                // points to a local `usize`. A null `out` with capacity 0 asks the
                // backend to size its answer.
                unsafe {
                    rattlekit_dispatch(
                        command.as_ptr().cast(),
                        command.len(),
                        payload.as_ptr(),
                        payload.len(),
                        if out.is_empty() {
                            std::ptr::null_mut()
                        } else {
                            out.as_mut_ptr()
                        },
                        out.len(),
                        out_len,
                    )
                }
            })
        }
        #[cfg(not(all(target_os = "linux", feature = "backend")))]
        {
            let _ = (command, payload);
            Err(AbiError::Unsupported)
        }
    }

    /// Shuts the backend down. Call once at exit; later calls (from any
    /// `Backend` copy) are no-ops.
    pub fn shutdown(&self) {
        #[cfg(all(target_os = "linux", feature = "backend"))]
        if self.init_code == RATTLEKIT_OK {
            // Wait for in-flight dispatches before closing the library.
            let _closing = LIFECYCLE
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !SHUTDOWN.swap(true, std::sync::atomic::Ordering::SeqCst) {
                // SAFETY: runs after a successful init, and the swap (under
                // the write guard) makes this the single shutdown call the
                // backend contract expects at exit.
                unsafe { rattlekit_app_shutdown() }
            }
        }
    }
}

impl CommandHandler for Backend {
    /// Runs one frontend command through the C ABI and parses the JSON reply.
    ///
    /// The payload is serialised as JSON, passed as the ABI's `payload` bytes,
    /// and the backend's JSON reply becomes the handler's `Ok` value. A
    /// missing/failed backend, a non-zero ABI return code, or a reply that is
    /// not JSON is [`InvokeError::Backend`].
    ///
    /// Register it with `Builder::invoke_handler(Backend::new())`; the
    /// backend is initialised on first use of the handler (or any
    /// [`Backend::new`]) and shut down with [`Backend::shutdown`] at exit.
    fn handle(&self, invoke: Invoke) -> InvokeResponse {
        let Ok(payload) = serde_json::to_vec(invoke.payload()) else {
            return Err(InvokeError::Backend);
        };
        match self.dispatch(invoke.command(), &payload) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| InvokeError::Backend),
            Err(_) => Err(InvokeError::Backend),
        }
    }
}

/// Two-phase buffer protocol: size with an empty buffer, fill, retry once if
/// the backend grew its answer between the calls.
///
/// `call` receives the output buffer and must write the written (or required)
/// length into the second argument. It returns an ABI return code.
#[cfg_attr(not(all(target_os = "linux", feature = "backend")), allow(dead_code))]
fn dispatch_two_phase<F>(mut call: F) -> Result<Vec<u8>, AbiError>
where
    F: FnMut(&mut [u8], &mut usize) -> c_int,
{
    // Phase 1: size. The backend writes the required length even on TOO_SMALL.
    let mut needed = 0usize;
    let code = call(&mut [], &mut needed);
    if code != RATTLEKIT_OK && code != RATTLEKIT_BUFFER_TOO_SMALL {
        return Err(AbiError::Backend(code));
    }

    // Phase 2: fill, with one retry in case the answer grew.
    let mut buf = vec![0u8; needed];
    let mut written = 0usize;
    for _ in 0..2 {
        let code = call(&mut buf, &mut written);
        match code {
            RATTLEKIT_OK => {
                buf.truncate(written.min(buf.len()));
                return Ok(buf);
            }
            RATTLEKIT_BUFFER_TOO_SMALL => buf.resize(written, 0),
            other => return Err(AbiError::Backend(other)),
        }
    }
    Err(AbiError::BufferTooSmall {
        needed: written,
        capacity: buf.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &[u8] = b"hello";

    // Fake backend that echoes DATA, sizing correctly on the first call.
    #[test]
    fn sizes_then_fills() {
        let mut calls = 0;
        let got = dispatch_two_phase(|buf, len| {
            calls += 1;
            *len = DATA.len();
            if buf.len() < DATA.len() {
                return RATTLEKIT_BUFFER_TOO_SMALL;
            }
            buf[..DATA.len()].copy_from_slice(DATA);
            RATTLEKIT_OK
        })
        .unwrap();
        assert_eq!(got, DATA);
        assert_eq!(calls, 2);
    }

    // Fake backend whose answer grows after the sizing call: one retry fixes it.
    #[test]
    fn retries_when_the_answer_grows() {
        let mut calls = 0;
        let got = dispatch_two_phase(|buf, len| {
            calls += 1;
            *len = if calls == 1 { 1 } else { 3 };
            if buf.len() < *len {
                return RATTLEKIT_BUFFER_TOO_SMALL;
            }
            buf[..3].copy_from_slice(b"abc");
            RATTLEKIT_OK
        })
        .unwrap();
        assert_eq!(got, b"abc");
        assert_eq!(calls, 3);
    }

    #[test]
    fn gives_up_after_one_retry() {
        let got = dispatch_two_phase(|_buf, len| {
            *len = 4;
            RATTLEKIT_BUFFER_TOO_SMALL
        });
        assert_eq!(
            got,
            Err(AbiError::BufferTooSmall {
                needed: 4,
                capacity: 4
            })
        );
    }

    #[test]
    fn a_second_sink_replaces_the_first() {
        // EVENT_SINK is process-wide and other tests share it, so this
        // asserts the routing (a later install wins), not an exact count.
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let first = std::sync::Arc::clone(&hits);
        set_event_sink(Box::new(move |_: &str, _: &[u8]| {
            first.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        event_sink().unwrap()("first", b"");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        let second = std::sync::Arc::clone(&hits);
        set_event_sink(Box::new(move |_: &str, _: &[u8]| {
            second.fetch_add(10, std::sync::atomic::Ordering::SeqCst);
        }));
        event_sink().unwrap()("second", b"");
        // The replacement ran, not the first sink.
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 11);
    }

    #[test]
    fn propagates_other_codes() {
        let got = dispatch_two_phase(|_buf, _len| RATTLEKIT_ERR);
        assert_eq!(got, Err(AbiError::Backend(RATTLEKIT_ERR)));
    }

    #[cfg(not(all(target_os = "linux", feature = "backend")))]
    #[test]
    fn backend_without_a_link_is_unsupported() {
        let backend = Backend::new();
        assert_eq!(backend.dispatch("greet", b"{}"), Err(AbiError::Unsupported));
        backend.shutdown();
    }

    #[cfg(not(all(target_os = "linux", feature = "backend")))]
    #[test]
    fn handler_without_a_link_is_a_backend_error() {
        let backend = Backend::new();
        let got = backend.handle(Invoke::new(1, "greet", serde_json::json!({"name": "x"})));
        assert_eq!(got, Err(InvokeError::Backend));
    }

    /// Test double for `abi/rattlekit.h`, written in Rust, not Rattle. It
    /// exists so the `backend` feature's handler and two-phase path can be
    /// tested in this crate without the Rattle toolchain. The example
    /// `examples/rattle-backend` links the real compiled backend instead.
    #[cfg(all(test, target_os = "linux", feature = "backend"))]
    mod stub {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};

        pub(super) static INITS: AtomicUsize = AtomicUsize::new(0);

        #[no_mangle]
        pub unsafe extern "C" fn rattlekit_app_init(host: *const RattleKitHost) -> c_int {
            if host.is_null() {
                return RATTLEKIT_ERR;
            }
            // Smells the host struct: the real backend asks it for the ABI version.
            // SAFETY: the caller passes a valid host for the call.
            let version =
                unsafe { (*host).abi_version.expect("host abi_version callback")((*host).user) };
            if version != RATTLEKIT_ABI_VERSION {
                return RATTLEKIT_ERR;
            }
            INITS.fetch_add(1, Ordering::SeqCst);
            RATTLEKIT_OK
        }

        #[no_mangle]
        pub unsafe extern "C" fn rattlekit_app_shutdown() {}

        #[no_mangle]
        pub unsafe extern "C" fn rattlekit_dispatch(
            command: *const c_char,
            command_len: usize,
            payload: *const u8,
            payload_len: usize,
            out: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
        ) -> c_int {
            // SAFETY: the host passes valid slices for the call; a zero length
            // may carry a dangling (non-null) pointer.
            let command = unsafe {
                if command_len == 0 {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(command.cast::<u8>(), command_len)
                }
            };
            let payload = unsafe {
                if payload_len == 0 {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(payload, payload_len)
                }
            };
            let body: &[u8] = match (command, payload) {
                (b"greet", b"{\"name\":\"world\"}") => b"{\"message\":\"hi world\"}",
                (b"bad", _) => b"oops",
                _ => return RATTLEKIT_ERR,
            };
            if out_len.is_null() {
                return RATTLEKIT_ERR;
            }
            // SAFETY: out_len is a valid host pointer for the call.
            unsafe {
                *out_len = body.len();
                if out.is_null() {
                    return RATTLEKIT_OK;
                }
                if out_cap < body.len() {
                    return RATTLEKIT_BUFFER_TOO_SMALL;
                }
                std::ptr::copy_nonoverlapping(body.as_ptr(), out, body.len());
            }
            RATTLEKIT_OK
        }
    }

    #[cfg(all(target_os = "linux", feature = "backend"))]
    #[test]
    fn handler_serialises_the_payload_and_parses_the_json_reply() {
        let backend = Backend::new();
        assert_eq!(stub::INITS.load(std::sync::atomic::Ordering::SeqCst), 1);
        let reply = backend.handle(Invoke::new(
            1,
            "greet",
            serde_json::json!({"name": "world"}),
        ));
        assert_eq!(reply, Ok(serde_json::json!({"message": "hi world"})));
        // A second `new` reuses the once-per-process init.
        assert_eq!(Backend::new().init_code, RATTLEKIT_OK);
        assert_eq!(stub::INITS.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[cfg(all(target_os = "linux", feature = "backend"))]
    #[test]
    fn handler_maps_backend_failures_and_non_json_replies_to_backend() {
        let backend = Backend::new();
        assert_eq!(
            backend.handle(Invoke::new(2, "fail", serde_json::json!({}))),
            Err(InvokeError::Backend)
        );
        assert_eq!(
            backend.handle(Invoke::new(3, "bad", serde_json::json!({}))),
            Err(InvokeError::Backend)
        );
    }
}
