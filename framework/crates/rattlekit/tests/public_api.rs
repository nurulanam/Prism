//! The public API an app names from its own crate compiles as documented.

#[cfg(feature = "wry")]
use rattlekit::Builder;
use rattlekit::{WindowAction, WindowConfig};

#[test]
fn window_types_are_reexported_at_the_crate_root() {
    let window: WindowConfig = serde_json::from_str(r#"{"label":"settings"}"#).unwrap();
    assert_eq!(window.label, "settings");
    let action = WindowAction::SetSize {
        width: 640,
        height: 480,
    };
    assert_eq!(
        action,
        WindowAction::SetSize {
            width: 640,
            height: 480
        }
    );
    let _ = [
        WindowAction::SetMinSize {
            width: Some(320),
            height: None,
        },
        WindowAction::SetMaxSize {
            width: None,
            height: None,
        },
        WindowAction::SetPosition { x: 10, y: 20 },
        WindowAction::Center,
        WindowAction::Show,
        WindowAction::Hide,
        WindowAction::Minimize,
        WindowAction::Unminimize,
        WindowAction::Maximize,
        WindowAction::Unmaximize,
        WindowAction::SetFullscreen(true),
    ];
}

#[cfg(feature = "wry")]
#[test]
fn builder_hooks_have_the_documented_signatures() {
    use rattlekit::{AppHandle, Manager};

    let _builder = Builder::new()
        .on_setup(|_handle: &AppHandle, _manager: &Manager| {})
        .on_close_requested(|label: &str| label != "main")
        .on_exit(|_manager: &Manager| {});
}
