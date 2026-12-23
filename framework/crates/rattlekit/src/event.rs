//! Event bus between backend and webview.

use std::sync::{Arc, RwLock};

use serde_json::Value;

use crate::error::Error;

/// Where an event is delivered.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EventTarget {
    /// Every open window.
    #[default]
    Any,
    /// Only the window with this label.
    Window(String),
}

/// An event emitted to the frontend.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    name: String,
    payload: Value,
    target: EventTarget,
}

impl Event {
    pub fn new(name: impl Into<String>, payload: Value) -> Self {
        Self {
            name: name.into(),
            payload,
            target: EventTarget::Any,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn payload(&self) -> &Value {
        &self.payload
    }

    pub fn target(&self) -> &EventTarget {
        &self.target
    }

    /// Targets this event at one window, by label. Emitting to a label that
    /// is not open is an error, never a silent drop.
    pub fn targeting(mut self, label: impl Into<String>) -> Self {
        self.target = EventTarget::Window(label.into());
        self
    }

    /// The JS that delivers this event, guarded so it is a no-op before the
    /// bridge exists or mid-navigation: it only calls `emit` when both
    /// `window.__RATTLEKIT__` and `window.__RATTLEKIT__.emit` exist.
    pub fn to_js(&self) -> String {
        format!(
            "if (window.__RATTLEKIT__ && window.__RATTLEKIT__.emit) window.__RATTLEKIT__.emit({}, JSON.parse({}))",
            crate::ipc::js_str(&self.name),
            crate::ipc::js_str(&self.payload.to_string())
        )
    }
}

/// Delivers an event to the webview. Installed by the app runtime.
type EmitterFn = dyn Fn(&Event) -> Result<(), Error> + Send + Sync;
type Emitter = Arc<EmitterFn>;

// shortcut: one emitter per process, not per app. A second app in the same
// process replaces it (see `set_emitter`); move it into `Manager` if
// multi-app processes ever matter.
static EMITTER: RwLock<Option<Emitter>> = RwLock::new(None);

/// Installs the process-wide emitter, replacing any earlier one: a process
/// that runs a second app must not keep delivering to the first one's dead
/// webviews.
pub fn set_emitter(emitter: Box<EmitterFn>) {
    *EMITTER
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::from(emitter));
}

/// The current emitter, cloned out so no lock is held while it runs.
pub(crate) fn emitter() -> Option<Emitter> {
    EMITTER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Emits an event to the frontend from anywhere in the app: a command
/// handler, a background thread, or the Rattle backend.
///
/// Returns an error when no webview is connected yet.
pub fn emit_to_frontend(name: impl Into<String>, payload: Value) -> Result<(), Error> {
    deliver(emitter().as_ref(), &Event::new(name, payload))
}

/// Emits an event to one window's webview, by label.
///
/// Returns an error when that window is not open.
pub fn emit_to_window(label: &str, name: impl Into<String>, payload: Value) -> Result<(), Error> {
    deliver(
        emitter().as_ref(),
        &Event::new(name, payload).targeting(label),
    )
}

fn deliver(emitter: Option<&Emitter>, event: &Event) -> Result<(), Error> {
    match emitter {
        Some(emitter) => emitter(event),
        None => Err(Error::Ipc("no frontend connected".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[test]
    fn delivers_to_emitter_or_errors() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let emitter: Emitter = Arc::new(move |event: &Event| {
            sink.lock().unwrap().push(event.to_js());
            Ok(())
        });
        let event = Event::new("tick", json!({"n": 1}));
        deliver(Some(&emitter), &event).unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(deliver(None, &event).is_err());
    }

    #[test]
    fn set_emitter_replaces_the_previous_one() {
        // EMITTER is process-wide and other tests share it, so this asserts
        // the routing (a later install wins), not an exact delivery count.
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let first = Arc::clone(&hits);
        set_emitter(Box::new(move |_: &Event| {
            first.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }));
        let _ = emit_to_frontend("first", Value::Null);
        let after_first = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(after_first, 1);

        let second = Arc::clone(&hits);
        set_emitter(Box::new(move |_: &Event| {
            second.fetch_add(10, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }));
        let _ = emit_to_frontend("second", Value::Null);
        // The replacement ran, not the first emitter.
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 11);
    }

    #[test]
    fn emitter_error_is_returned() {
        let emitter: Emitter = Arc::new(|_: &Event| Err(Error::Ipc("webview gone".into())));
        let error = deliver(Some(&emitter), &Event::new("x", Value::Null)).unwrap_err();
        assert!(error.to_string().contains("webview gone"), "{error}");
    }

    #[test]
    fn targeting_addresses_one_window() {
        let event = Event::new("tick", Value::Null);
        assert_eq!(event.target(), &EventTarget::Any);
        let event = event.targeting("settings");
        assert_eq!(event.target(), &EventTarget::Window("settings".into()));
        // The JS is the same: the emitter picks the webview.
        assert_eq!(
            event.to_js(),
            r#"if (window.__RATTLEKIT__ && window.__RATTLEKIT__.emit) window.__RATTLEKIT__.emit("tick", JSON.parse("null"))"#
        );
    }

    #[test]
    fn formats_event() {
        let event = Event::new("note-saved", json!({"id": 3}));
        assert_eq!(
            event.to_js(),
            r#"if (window.__RATTLEKIT__ && window.__RATTLEKIT__.emit) window.__RATTLEKIT__.emit("note-saved", JSON.parse("{\"id\":3}"))"#
        );
    }

    #[test]
    fn escapes_quotes_in_name() {
        let event = Event::new(r#"say "hi""#, Value::Null);
        assert_eq!(
            event.to_js(),
            r#"if (window.__RATTLEKIT__ && window.__RATTLEKIT__.emit) window.__RATTLEKIT__.emit("say \"hi\"", JSON.parse("null"))"#
        );
    }
}
