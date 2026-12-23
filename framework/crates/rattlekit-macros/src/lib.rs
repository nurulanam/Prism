//! Proc macros for RattleKit.
//!
//! [`generate_context!`] reads `rattlekit.json` at compile time and embeds the
//! configuration plus the frontend assets in the binary. [`generate_handler!`]
//! turns a list of command functions into the IPC dispatch closure, and
//! [`command`] turns a typed function into one of those command functions.
//!
//! Proc macros cannot emit `cargo:rerun-if-changed`; the app's build script
//! does that through `rattlekit-build`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use rattlekit_config::Config;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{FnArg, Ident, Path as CommandPath, ReturnType, Token, Type};

/// Expands to a `rattlekit::Context` with the app configuration and embedded assets.
///
/// The configuration comes from `RATTLEKIT_CONFIG` when set, else
/// `rattlekit.json` in `CARGO_MANIFEST_DIR`, else (when the manifest dir has
/// none) `../rattlekit.json`, the layout `rattlekit init` makes with the host
/// crate in `host/`. Frontend assets are embedded from
/// `build.frontendDist`, even when `build.devUrl` is set: the runtime only
/// uses the dev URL in development, so a release build from a dev config
/// still needs the embedded UI. A configured `frontendDist` that does not
/// exist is a compile error; the asset table is empty only when it is unset.
///
/// ```ignore
/// use rattlekit::Builder;
///
/// fn main() -> rattlekit::Result<()> {
///     Builder::new().run(rattlekit::generate_context!())
/// }
/// ```
#[proc_macro]
pub fn generate_context(_input: TokenStream) -> TokenStream {
    expand_context()
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Expands to an IPC dispatch closure over the given command paths.
///
/// Each command is matched by the last segment of its path, e.g. `greet` for
/// `commands::greet`. Command functions take a `rattlekit::ipc::Invoke` and return a
/// `rattlekit::ipc::InvokeResponse`.
///
/// ```ignore
/// #[rattlekit::command]
/// fn greet(name: String) -> Result<String, String> {
///     Ok(format!("hello, {name}"))
/// }
///
/// let handler = rattlekit::generate_handler![greet];
/// ```
///
/// `generate_handler!` matches each command to the hidden `__cmd__<name>`
/// wrapper that `#[command]` emits next to its function, so an attribute is
/// required; a plain function with no wrapper fails to compile. `#[command(raw)]`
/// makes a function that takes `Invoke` directly a command.
///
/// The hidden wrapper `#[command]` emits takes the command function's
/// visibility, so `generate_handler!` can name it from another module only
/// when the function is at least `pub(crate)`. A private command works from
/// the module that defines it.
#[proc_macro]
pub fn generate_handler(input: TokenStream) -> TokenStream {
    expand_handler(input.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Turns a typed function into an IPC command.
///
/// ```ignore
/// #[rattlekit::command]
/// fn add(a: u32, b: u32) -> Result<u32, String> {
///     Ok(a + b)
/// }
/// ```
///
/// The original function is kept unchanged: same name, signature, body and
/// visibility, so normal Rust code still calls `add(1, 2)`. Next to it the
/// macro emits a hidden wrapper, `__cmd__add`, that takes an
/// `rattlekit::ipc::Invoke` and returns a `rattlekit::ipc::InvokeResponse`;
/// `generate_handler![add]` dispatches to that wrapper by name.
///
/// # Payload
///
/// - no payload arguments: the payload is ignored, even when it is not null,
/// - one or more: the payload is a JSON object with one field per argument,
///   named after the argument, so `fn inc(n: u32)` takes `{"n": 3}` and
///   `invoke("inc", { n: 3 })` is the matching call. A `null` payload counts
///   as `{}`, so a command whose arguments are all `Option` also accepts
///   `invoke("x")`. A missing or unknown field is an error that names it,
/// - `payload = "arg"`: the one payload argument is the whole payload, a bare
///   value or a struct, for `fn save(note: Note)` taking the note object
///   itself:
///
/// ```ignore
/// #[rattlekit::command(payload = "arg")]
/// fn save(note: Note) -> Result<(), String> { /* takes `{"title": "..."}` */ }
/// ```
///
/// `payload = "object"` states the default explicitly.
///
/// Payload arguments are owned: a `&str` argument is a compile error, take a
/// `String`.
///
/// `#[command(raw)]` skips payload parsing: the single argument is the
/// `Invoke` itself, for commands that read it directly.
///
/// A payload that does not deserialize returns
/// `rattlekit::ipc::InvokeError::InvalidPayload` with the serde error.
///
/// # Injected arguments
///
/// An argument is not part of the payload when its type is one of these:
///
/// - `&rattlekit::Manager`, `std::sync::Arc<rattlekit::Manager>`, or
///   `rattlekit::Manager` (by value: a clone of the shared handle),
/// - any path ending in `AppHandle` (`&AppHandle` or `Arc<AppHandle>`, which
///   needs `wry`),
/// - with `#[command(window)]`, the argument named `window` (`&str` or
///   `String`): the label of the window that sent the invoke.
///
/// Injected arguments do not count towards the payload shape, and they keep
/// their position in the call:
///
/// ```ignore
/// #[rattlekit::command]
/// fn greet(state: &Manager, name: String) -> Result<String, String> {
///     let prefix = state.state::<Greeting>().prefix;
///     Ok(format!("{prefix}, {name}"))
/// } // takes `{"name": "world"}`, like `fn greet(name: String)`
/// ```
///
/// The manager is the one of the app that dispatched the call, so
/// `Manager::state::<T>()` reads what `Builder::manage` inserted, and while
/// the app runs it also holds the `AppHandle`. Two apps in one process each
/// see their own.
///
/// The window label comes from the host, never from the page, so a page
/// cannot claim to be another window. It works with `raw` too:
///
/// ```ignore
/// #[rattlekit::command(window)]
/// fn whoami(window: &str) -> Result<String, String> { Ok(window.to_string()) }
/// ```
///
/// A command that is not dispatched through an `App` (a bare
/// `Invoke::new`) has no manager and panics when it asks for one.
///
/// # Errors
///
/// The function must return `Result<T, E>` with `T: Serialize` and
/// `E: Serialize + Display`. `Ok(value)` becomes the JSON value of `value`.
/// `Err(err)` becomes `rattlekit::ipc::InvokeError::App` with `err.to_string()` as
/// `message`, the JSON value of `err` as `data` (null if it cannot be
/// serialized), and as `code` either the short name of `E` (`Error` for both
/// `a::Error` and `b::Error`) or, with `#[command(code = "...")]`, that
/// string:
///
/// ```ignore
/// #[rattlekit::command(code = "note_not_found")]
/// fn load(id: String) -> Result<Note, LoadError> { /* ... */ }
/// ```
///
/// # Dependencies
///
/// The generated code names `::rattlekit` and `::std` only: serde comes
/// through `rattlekit`'s re-exports (`::rattlekit::serde` and
/// `::rattlekit::serde_json`), so a crate using this macro needs no direct
/// serde dependency. `E` only needs `Display` and `Serialize`.
/// `#[derive]`s of your own still need serde with the `derive` feature in
/// your `Cargo.toml`, which `rattlekit` turns on for you.
#[proc_macro_attribute]
pub fn command(attr: TokenStream, item: TokenStream) -> TokenStream {
    expand_command(attr.into(), item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// How the payload is deserialized: an object with one field per argument
/// unless `#[command(payload = "arg")]` takes the bare value.
#[derive(Clone, Copy, PartialEq)]
enum PayloadShape {
    /// The payload is the single argument itself.
    Arg,
    /// The payload is an object with one field per argument.
    Object,
}

/// `#[command]`, `#[command(raw)]`, or `#[command(code = "note_not_found", payload = "object")]`.
#[derive(Default)]
struct CommandAttr {
    code: Option<syn::LitStr>,
    payload: Option<(PayloadShape, Span)>,
    raw: bool,
    /// `window`: inject the calling window's label into the argument named
    /// `window` instead of deserializing it from the payload.
    window: bool,
}

impl Parse for CommandAttr {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut attr = Self::default();
        while !input.is_empty() {
            let ident: syn::Ident = input.parse()?;
            match ident.to_string().as_str() {
                "raw" => {
                    if attr.raw {
                        return Err(syn::Error::new(ident.span(), "duplicate `raw` argument"));
                    }
                    attr.raw = true;
                }
                "window" => {
                    if attr.window {
                        return Err(syn::Error::new(ident.span(), "duplicate `window` argument"));
                    }
                    attr.window = true;
                }
                "code" => {
                    input.parse::<Token![=]>()?;
                    if attr.code.is_some() {
                        return Err(syn::Error::new(ident.span(), "duplicate `code` argument"));
                    }
                    attr.code = Some(input.parse()?);
                }
                "payload" => {
                    input.parse::<Token![=]>()?;
                    if attr.payload.is_some() {
                        return Err(syn::Error::new(ident.span(), "duplicate `payload` argument"));
                    }
                    let shape: syn::LitStr = input.parse()?;
                    let parsed = match shape.value().as_str() {
                        "arg" => PayloadShape::Arg,
                        "object" => PayloadShape::Object,
                        other => {
                            return Err(syn::Error::new(
                                shape.span(),
                                format!(
                                    "unknown payload shape `{other}`: expected `arg` or `object`"
                                ),
                            ))
                        }
                    };
                    attr.payload = Some((parsed, shape.span()));
                }
                other => {
                    return Err(syn::Error::new(
                        ident.span(),
                        format!(
                            "unknown #[command] argument `{other}`: expected `raw`, `window`, `code = \"...\"` or `payload = \"...\"`"
                        ),
                    ))
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(attr)
    }
}

fn expand_command(attr: TokenStream2, input: TokenStream2) -> syn::Result<TokenStream2> {
    let attr: CommandAttr = syn::parse2(attr)?;
    let func: syn::ItemFn = syn::parse2(input)?;
    if let Some(asyncness) = func.sig.asyncness {
        return Err(syn::Error::new_spanned(
            asyncness,
            "#[rattlekit::command] functions cannot be async",
        ));
    }
    // The impl is rebuilt as a safe fn, so an `unsafe fn` would silently
    // lose its contract (or fail with E0133 in the body).
    if let Some(unsafety) = func.sig.unsafety {
        return Err(syn::Error::new_spanned(
            unsafety,
            "#[rattlekit::command] functions cannot be unsafe",
        ));
    }
    if !func.sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &func.sig.generics,
            "#[rattlekit::command] functions cannot be generic",
        ));
    }

    let ident = &func.sig.ident;
    // Reserved prefix, so the wrapper cannot collide with a user function.
    let wrapper_ident = format_ident!("__cmd__{ident}");
    let args_ident = format_ident!("__RattleKit{}Args", ident);
    let vis = &func.vis;
    let attrs = &func.attrs;
    let block = &func.block;
    let output = &func.sig.output;

    // Every argument in order: its name, its type, and whether it is
    // injected (the manager or the app handle) instead of taken from the
    // payload.
    let mut params: Vec<Param> = Vec::new();
    for input in &func.sig.inputs {
        match input {
            FnArg::Receiver(receiver) => {
                return Err(syn::Error::new_spanned(
                    receiver,
                    "commands cannot take self",
                ))
            }
            FnArg::Typed(arg) => {
                let syn::Pat::Ident(pat) = &*arg.pat else {
                    return Err(syn::Error::new_spanned(
                        &arg.pat,
                        "command arguments must be plain identifiers",
                    ));
                };
                let ty = (*arg.ty).clone();
                let injected = match injection(&ty, &pat.ident, attr.window) {
                    Ok(injected) => injected,
                    Err(error) => return Err(syn::Error::new_spanned(&arg.ty, error)),
                };
                // Payload arguments are deserialized into an owned struct.
                if injected.is_none() && matches!(ty, Type::Reference(_)) {
                    return Err(syn::Error::new_spanned(
                        &arg.ty,
                        format!(
                            "payload argument `{}` cannot be a reference: take an owned type \
                             (`String` instead of `&str`)",
                            pat.ident
                        ),
                    ));
                }
                params.push(Param {
                    ident: pat.ident.clone(),
                    ty,
                    injected,
                });
            }
        }
    }
    if attr.window
        && !params
            .iter()
            .any(|param| matches!(param.injected, Some(Injection::Window)))
    {
        return Err(syn::Error::new(
            ident.span(),
            "`#[command(window)]` needs an argument named `window`",
        ));
    }
    // The payload arguments, in declaration order.
    let payload_params: Vec<&Param> = params
        .iter()
        .filter(|param| param.injected.is_none())
        .collect();
    let inputs = &func.sig.inputs;
    let field_idents: Vec<_> = payload_params.iter().map(|param| &param.ident).collect();
    let field_tys: Vec<_> = payload_params.iter().map(|param| &param.ty).collect();

    // Payload parsing and the call into the original function: an object
    // keyed by argument name unless the attribute takes the bare value.
    let shape = match attr.payload {
        Some((shape, _)) => Some(shape),
        None if payload_params.is_empty() => None,
        None => Some(PayloadShape::Object),
    };
    // Locals the injected arguments borrow from. Bound before the payload is
    // parsed (a payload field may shadow `invoke`) and owned, so `raw` can
    // still move `invoke` into the call.
    let needs_manager = params.iter().any(|param| {
        matches!(
            param.injected,
            Some(Injection::Manager | Injection::AppHandle)
        )
    });
    let needs_window = params
        .iter()
        .any(|param| matches!(param.injected, Some(Injection::Window)));
    let manager_local = needs_manager
        .then(|| quote! { let __rk_manager = ::std::sync::Arc::clone(invoke.manager()); });
    let window_local = needs_window
        .then(|| quote! { let __rk_window = ::std::string::String::from(invoke.window()); });
    if let Some((_, span)) = attr.payload {
        if matches!(shape, Some(PayloadShape::Object)) && payload_params.is_empty() {
            return Err(syn::Error::new(
                span,
                "an object payload needs at least one non-injected argument",
            ));
        }
        if matches!(shape, Some(PayloadShape::Arg)) && payload_params.len() != 1 {
            return Err(syn::Error::new(
                span,
                "`payload = \"arg\"` needs exactly one non-injected argument",
            ));
        }
    }
    // `raw`: the function takes the `Invoke` and returns the response itself.
    // Injected arguments are still allowed, and keep their position.
    let body = if attr.raw {
        if payload_params.len() != 1 {
            return Err(syn::Error::new(
                ident.span(),
                "`#[command(raw)]` needs exactly one argument, the `Invoke`",
            ));
        }
        // The raw argument is the `Invoke`, whatever its name (`invoke`,
        // `_invoke`).
        let call = call_args(&params, || Some(quote! { invoke }));
        quote! { #ident(#call) }
    } else {
        let err_ty = result_types(output)?.1;
        let code = match &attr.code {
            Some(code) => quote! { ::std::string::String::from(#code) },
            None => {
                let name = match &err_ty {
                    // `Result<T, E>`: the error type's short name.
                    Some(err_ty) => quote! {
                        ::std::any::type_name::<#err_ty>()
                            .rsplit("::")
                            .next()
                            .unwrap_or("error")
                    },
                    // A result alias hides its error type, so the code is
                    // the alias's own name (`Result`), not the hidden error's.
                    None => {
                        let Ok(Type::Path(path)) = ty_of(output) else {
                            return Err(syn::Error::new_spanned(
                                output,
                                "commands must return Result<T, E>",
                            ));
                        };
                        let name = path
                            .path
                            .segments
                            .last()
                            .map(|segment| segment.ident.to_string())
                            .unwrap_or_else(|| "error".into());
                        quote! { #name }
                    }
                };
                quote! { ::std::string::String::from(#name) }
            }
        };
        // `arg` is the deserialized payload argument, when there is one.
        let call = match shape {
            None => {
                let call = call_args(&params, || None);
                quote! { #ident(#call) }
            }
            Some(PayloadShape::Arg) => {
                let call = call_args(&params, || Some(quote! { arg }));
                quote! {
                    let arg = ::rattlekit::serde::Deserialize::deserialize(invoke.payload())
                        .map_err(|err| ::rattlekit::ipc::InvokeError::InvalidPayload(err.to_string()))?;
                    #ident(#call)
                }
            }
            Some(PayloadShape::Object) => {
                let call = call_args(&params, || None);
                let expected_fields = payload_params
                    .iter()
                    .map(|param| format!("`{}`", param.ident))
                    .collect::<Vec<_>>()
                    .join(", ");
                let wrong_shape = format!("expected an object with fields {expected_fields}");
                quote! {
                    #[allow(non_camel_case_types)]
                    #[derive(::rattlekit::serde::Deserialize)]
                    #[serde(crate = "::rattlekit::serde", deny_unknown_fields)]
                    struct #args_ident {
                        #(#field_idents: #field_tys,)*
                    }
                    // `null` is `{}`, so all-`Option` commands accept `invoke("x")`.
                    let __rk_empty = ::rattlekit::serde_json::Value::Object(
                        ::rattlekit::serde_json::Map::new(),
                    );
                    let __rk_payload = match invoke.payload() {
                        ::rattlekit::serde_json::Value::Null => &__rk_empty,
                        other => other,
                    };
                    // Name the fields instead of serde's private wrapper type.
                    if !__rk_payload.is_object() {
                        return ::std::result::Result::Err(
                            ::rattlekit::ipc::InvokeError::InvalidPayload(
                                ::std::string::String::from(#wrong_shape),
                            ),
                        );
                    }
                    let #args_ident { #(#field_idents,)* } = ::rattlekit::serde::Deserialize::deserialize(__rk_payload)
                        .map_err(|err| ::rattlekit::ipc::InvokeError::InvalidPayload(err.to_string()))?;
                    #ident(#call)
                }
            }
        };
        quote! {
            match { #call } {
                ::std::result::Result::Ok(value) => ::rattlekit::serde_json::to_value(value)
                    .map_err(|_| ::rattlekit::ipc::InvokeError::Backend),
                ::std::result::Result::Err(err) => ::std::result::Result::Err(
                    ::rattlekit::ipc::InvokeError::App {
                        code: #code,
                        message: ::std::string::ToString::to_string(&err),
                        // `Serialize` errors become `data`; the rest (like
                        // `rattlekit::Error`) give null. The inherent method
                        // on `&T: Serialize` wins over the blanket trait.
                        data: {
                            use ::rattlekit::ipc::{ErrorData, NullData as _};
                            ErrorData(&err).error_data()
                        },
                    },
                ),
            }
        }
    };

    Ok(quote! {
        #(#attrs)*
        #vis fn #ident(#inputs) #output #block

        // The IPC wrapper: reserved name, so the user's function keeps its own.
        #[doc(hidden)]
        #vis fn #wrapper_ident(
            invoke: ::rattlekit::ipc::Invoke,
        ) -> ::rattlekit::ipc::InvokeResponse {
            #manager_local
            #window_local
            #body
        }
    })
}

/// The type a return type names (`-> T` gives `T`).
fn ty_of(output: &ReturnType) -> syn::Result<&Type> {
    match output {
        ReturnType::Type(_, ty) => Ok(ty),
        ReturnType::Default => Err(syn::Error::new_spanned(
            output,
            "commands must return Result<T, E>",
        )),
    }
}

/// The ok and error types of a command's return type.
///
/// `Result<T, E>` gives both. A result alias with one argument gives only
/// the ok type: its error type is the alias's default, which the macro
/// cannot see, so the error is `None`. Anything else is an error, never a
/// silent `()`.
fn result_types(output: &ReturnType) -> syn::Result<(Type, Option<Type>)> {
    let err = || syn::Error::new_spanned(output, "commands must return Result<T, E>");
    let ReturnType::Type(_, ty) = output else {
        return Err(err());
    };
    let Type::Path(path) = &**ty else {
        return Err(err());
    };
    let segment = path.path.segments.last().ok_or_else(err)?;
    if segment.ident != "Result" {
        return Err(err());
    }
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(err());
    };
    let mut types = args.args.iter().filter_map(|arg| match arg {
        syn::GenericArgument::Type(ty) => Some(ty.clone()),
        _ => None,
    });
    match (types.next(), types.next(), types.next()) {
        (Some(ok), Some(err_ty), None) => Ok((ok, Some(err_ty))),
        // A result alias (`rattlekit::Result<T>`, `anyhow::Result<T>`) hides
        // its error type behind a default.
        (Some(ok), None, None) => Ok((ok, None)),
        _ => Err(err()),
    }
}

/// One command argument: its name, its declared type, and `Some` when it is
/// injected (and how) instead of taken from the payload.
struct Param {
    ident: Ident,
    ty: Type,
    injected: Option<Injection>,
}

/// What an injected argument receives.
#[derive(Clone, Copy)]
enum Injection {
    /// The app's `Manager`.
    Manager,
    /// The `AppHandle` managed while the app runs.
    AppHandle,
    /// The label of the calling window, `#[command(window)]`.
    Window,
}

/// `Some(kind)` when the argument is injected instead of deserialized,
/// `None` when it is a payload argument. `window` is `#[command(window)]`,
/// which marks the argument named `window`.
fn injection(ty: &Type, ident: &Ident, window: bool) -> Result<Option<Injection>, String> {
    if window && ident == "window" {
        return window_arg(ty);
    }
    Ok(match core_type(ty).as_deref() {
        Some("Manager") => Some(Injection::Manager),
        Some("AppHandle") => Some(Injection::AppHandle),
        _ => None,
    })
}

/// The innermost named type: references and the shared wrappers (`Arc`,
/// `Rc`, `Box`) are peeled, so `&std::sync::Arc<Manager>` is `Manager`.
fn core_type(ty: &Type) -> Option<String> {
    match ty {
        Type::Reference(reference) => core_type(&reference.elem),
        Type::Path(path) => {
            let segment = path.path.segments.last()?;
            let name = segment.ident.to_string();
            if !matches!(name.as_str(), "Arc" | "Rc" | "Box") {
                return Some(name);
            }
            let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
                return Some(name);
            };
            args.args
                .iter()
                .find_map(|arg| match arg {
                    syn::GenericArgument::Type(ty) => core_type(ty),
                    _ => None,
                })
                .or(Some(name))
        }
        _ => None,
    }
}

/// The argument named `window` under `#[command(window)]`: it receives the
/// calling window's label, so it must be `&str` or `String`.
fn window_arg(ty: &Type) -> Result<Option<Injection>, String> {
    let is_label = match ty {
        Type::Reference(reference) => is_label_type(&reference.elem),
        other => is_label_type(other),
    };
    if !is_label {
        return Err("`#[command(window)]` needs `&str` or `String`".into());
    }
    Ok(Some(Injection::Window))
}

fn is_label_type(ty: &Type) -> bool {
    matches!(ty, Type::Path(path) if path.path.is_ident("str") || path.path.is_ident("String"))
}

/// A path as written, spaces removed: `a::get`.
fn path_text(path: &CommandPath) -> String {
    quote!(#path).to_string().replace(' ', "")
}

/// The argument list of the call into the user's function: injected arguments
/// are built from the runtime, payload arguments from `payload` (the
/// expression that binds them, or `None` to use their own names, as the
/// object shape does).
fn call_args(params: &[Param], payload: impl Fn() -> Option<TokenStream2>) -> TokenStream2 {
    let args = params.iter().map(
        |Param {
             ident,
             ty,
             injected,
         }| {
            if injected.is_none() {
                return payload().unwrap_or_else(|| quote! { #ident });
            }
            injection_expr(ty, injected.unwrap())
        },
    );
    quote! { #(#args),* }
}

/// The expression for an injected argument, matching its declared type: a
/// reference borrows, `Arc<T>` takes the shared handle, a bare `Manager` a
/// clone. It reads the `__rk_*` locals the wrapper binds from the `Invoke`.
fn injection_expr(ty: &Type, kind: Injection) -> TokenStream2 {
    let by_ref = matches!(ty, Type::Reference(_));
    let arc = matches!(
        ty,
        Type::Reference(reference) if matches!(&*reference.elem, Type::Path(path) if path.path.segments.last().is_some_and(|s| s.ident == "Arc"))
    ) || matches!(ty, Type::Path(path) if path.path.segments.last().is_some_and(|s| s.ident == "Arc"));
    match kind {
        Injection::Window => {
            if by_ref {
                quote! { &__rk_window }
            } else {
                quote! { __rk_window }
            }
        }
        Injection::Manager => match (by_ref, arc) {
            (true, true) => quote! { &__rk_manager },
            (true, false) => quote! { &*__rk_manager },
            (false, true) => quote! { ::std::sync::Arc::clone(&__rk_manager) },
            (false, false) => quote! { ::rattlekit::Manager::clone(&__rk_manager) },
        },
        Injection::AppHandle => match (by_ref, arc) {
            (true, true) => {
                quote! { &__rk_manager.state::<::rattlekit::app::AppHandle>() }
            }
            (true, false) => {
                quote! { &*__rk_manager.state::<::rattlekit::app::AppHandle>() }
            }
            (false, true) => {
                quote! { __rk_manager.state::<::rattlekit::app::AppHandle>() }
            }
            // The handle lives in the manager behind an Arc and is not `Clone`,
            // so it cannot be given away by value.
            (false, false) => quote! {
                compile_error!(
                    "an injected `AppHandle` must be `&AppHandle` or `Arc<AppHandle>`"
                )
            },
        },
    }
}

fn expand_context() -> syn::Result<TokenStream2> {
    let config_path = config_path()?;
    let config =
        Config::from_path(&config_path).map_err(|err| syn::Error::new(Span::call_site(), err))?;
    let raw = std::fs::read_to_string(&config_path).map_err(|err| {
        syn::Error::new(
            Span::call_site(),
            format!("failed to read {}: {err}", config_path.display()),
        )
    })?;
    let assets = assets(&config_path, &config)?;
    let capabilities = capabilities(&config_path, &config)?;

    // Proc-macro output cannot contain `$crate` (that only expands inside
    // `macro_rules!`), so the emitted code names the re-exporting crate directly.
    Ok(quote! {
        ::rattlekit::Context::from_json(#raw, #assets, #capabilities)
    })
}

fn config_path() -> syn::Result<PathBuf> {
    if let Some(path) = std::env::var_os("RATTLEKIT_CONFIG") {
        return Ok(PathBuf::from(path));
    }
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "CARGO_MANIFEST_DIR is not set: set RATTLEKIT_CONFIG to the rattlekit.json path",
        )
    })?;
    Ok(find_config(Path::new(&manifest_dir)))
}

/// `rattlekit.json` in `dir`, else the one in its parent (a host crate in
/// `host/` next to the app's config). With neither, the first path, so the
/// read error names where it looked.
fn find_config(dir: &Path) -> PathBuf {
    let own = dir.join("rattlekit.json");
    let parent = dir.join("..").join("rattlekit.json");
    if !own.exists() && parent.exists() {
        parent
    } else {
        own
    }
}

fn assets(config_path: &Path, config: &Config) -> syn::Result<TokenStream2> {
    if config.build.frontend_dist.is_empty() {
        return Ok(quote! { &[] });
    }

    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let dir = config_dir.join(&config.build.frontend_dist);
    if !dir.is_dir() {
        // Embedding nothing would ship a release binary that 404s every asset.
        return Err(syn::Error::new(
            Span::call_site(),
            format!("frontendDist {} does not exist", dir.display()),
        ));
    }
    let root = dir.canonicalize().map_err(|err| {
        syn::Error::new(
            Span::call_site(),
            format!("failed to resolve frontendDist {}: {err}", dir.display()),
        )
    })?;

    let mut files = Vec::new();
    walk(&root, &root, &mut files).map_err(|err| {
        syn::Error::new(
            Span::call_site(),
            format!("failed to read frontendDist {}: {err}", root.display()),
        )
    })?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let entries = files.iter().map(|(key, path)| {
        // include_bytes! wants a portable path; forward slashes work on every target.
        let path = path.to_string_lossy().replace('\\', "/");
        quote! { (#key, include_bytes!(#path) as &'static [u8]) }
    });

    Ok(quote! { &[ #(#entries),* ] })
}

/// Embeds every capability file referenced by `app.security.capabilities` as
/// `(name, contents)`. References resolve under `<config dir>/capabilities/`.
/// Inline capabilities are handled at runtime, so they are skipped here.
fn capabilities(config_path: &Path, config: &Config) -> syn::Result<TokenStream2> {
    use rattlekit_config::capability::{capability_file, capability_key, CapabilityEntry};

    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in &config.app.security.capabilities {
        let CapabilityEntry::Reference(name) = entry else {
            continue;
        };
        // Same rule as Acl::from_config, shared from rattlekit-config: a bare
        // name is under `capabilities/`, and the whole reference is the key,
        // so `a/default.json` and `b/default.json` never collide.
        let file = capability_file(name).map_err(|err| syn::Error::new(Span::call_site(), err))?;
        let key = capability_key(name).map_err(|err| syn::Error::new(Span::call_site(), err))?;
        if !seen.insert(key.clone()) {
            return Err(syn::Error::new(
                Span::call_site(),
                format!("capability {key} is referenced twice"),
            ));
        }
        // Same layout as the runtime's default capabilities dir:
        // `<config dir>/capabilities/<file without the prefix>`.
        let path = config_dir
            .join("capabilities")
            .join(file.strip_prefix("capabilities/").unwrap_or(&file));
        let text = std::fs::read_to_string(&path).map_err(|err| {
            syn::Error::new(
                Span::call_site(),
                format!("failed to read capability {}: {err}", path.display()),
            )
        })?;
        entries.push(quote! { (#key, #text) });
    }
    Ok(quote! { &[ #(#entries),* ] })
}

/// Collect `(url path, file path)` for every file under `dir`. The URL path is
/// relative to `root`, with a leading `/`.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let meta = std::fs::symlink_metadata(&path)?;
        // Dotfiles (.DS_Store and friends) and sourcemaps are build noise;
        // only files, so a real dir like `.well-known/` is still embedded.
        if meta.is_file() && (name.starts_with('.') || name.ends_with(".map")) {
            continue;
        }
        if meta.file_type().is_symlink() {
            println!("cargo:warning=skipping symlink {}", path.display());
        } else if meta.is_dir() {
            walk(root, &path, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
            let key = rel
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push((format!("/{key}"), path));
        }
    }
    Ok(())
}

struct CommandList(Punctuated<CommandPath, Token![,]>);

impl Parse for CommandList {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        Ok(Self(Punctuated::parse_terminated(input)?))
    }
}

fn expand_handler(input: TokenStream2) -> syn::Result<TokenStream2> {
    let commands: CommandList = syn::parse2(input)?;
    // Command name -> the first path that used it. Dispatch matches on the
    // last segment, so `a::get` and `b::get` would silently be one arm.
    let mut seen: HashMap<String, CommandPath> = HashMap::new();
    let mut arms = Vec::with_capacity(commands.0.len());

    for path in &commands.0 {
        let Some(segment) = path.segments.last() else {
            return Err(syn::Error::new_spanned(path, "empty command path"));
        };
        let name = segment.ident.to_string();
        if let Some(first) = seen.insert(name.clone(), path.clone()) {
            let first = path_text(&first);
            let second = path_text(path);
            return Err(syn::Error::new_spanned(
                path,
                format!("duplicate command `{name}`: `{first}` and `{second}`"),
            ));
        }
        // `#[command]` emits the wrapper as `__cmd__<name>` next to the function.
        let mut target_path = path.clone();
        target_path.segments.last_mut().unwrap().ident = format_ident!("__cmd__{name}");
        arms.push(quote! {
            #name => #target_path(invoke),
        });
    }

    Ok(quote! {
        move |invoke: ::rattlekit::ipc::Invoke| -> ::rattlekit::ipc::InvokeResponse {
            match invoke.command() {
                #(#arms)*
                _ => Err(::rattlekit::ipc::InvokeError::CommandNotFound),
            }
        }
    })
}

#[cfg(test)]
mod command_tests {
    use super::*;

    fn expand(source: &str) -> String {
        expand_with("", source)
    }

    fn expand_with(attr: &str, source: &str) -> String {
        try_expand(attr, source).unwrap().to_string()
    }

    fn try_expand(attr: &str, source: &str) -> syn::Result<TokenStream2> {
        expand_command(attr.parse().unwrap(), source.parse().unwrap())
    }

    #[test]
    fn config_falls_back_to_the_parent_dir() {
        let root =
            std::env::temp_dir().join(format!("rattlekit-macros-config-{}", std::process::id()));
        let host = root.join("host");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&host).unwrap();
        // Neither exists: the manifest dir's path, for a clear error.
        assert_eq!(find_config(&host), host.join("rattlekit.json"));
        std::fs::write(root.join("rattlekit.json"), "{}").unwrap();
        assert_eq!(find_config(&host), host.join("..").join("rattlekit.json"));
        // A config in the manifest dir wins.
        std::fs::write(host.join("rattlekit.json"), "{}").unwrap();
        assert_eq!(find_config(&host), host.join("rattlekit.json"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reference_payload_arguments_are_rejected() {
        let err = try_expand("", "fn f(name: &str) -> Result<(), String> { Ok(()) }")
            .unwrap_err()
            .to_string();
        assert!(err.contains("`String` instead of `&str`"), "{err}");
    }

    #[test]
    fn multi_arg_uses_an_object_payload_in_order() {
        let output = expand("fn add(a: u32, b: u32) -> Result<u32, String> { Ok(a + b) }");
        assert!(output.contains("struct __RattleKitaddArgs"), "{output}");
        assert!(output.contains("a : u32 , b : u32"));
        assert!(output.contains("fn add (a : u32 , b : u32)"), "{output}");
        assert!(output.contains("fn __cmd__add (invoke"), "{output}");
    }

    #[test]
    fn object_payload_names_the_expected_fields_on_a_wrong_shape() {
        let output = expand("fn add(a: u32, b: u32) -> Result<u32, String> { Ok(a + b) }");
        assert!(
            output.contains("expected an object with fields `a`, `b`"),
            "{output}"
        );
    }

    #[test]
    fn single_arg_is_an_object_field_unless_payload_arg() {
        let source = "fn save(note: Note) -> Result<(), String> { Ok(()) }";
        assert!(expand(source).contains("struct __RattleKitsaveArgs"));
        let output = expand_with(r#"payload = "arg""#, source);
        assert!(!output.contains("struct __RattleKitsaveArgs"), "{output}");
    }

    #[test]
    fn no_arg_command_ignores_the_payload() {
        let output = expand("fn ping() -> Result<String, String> { Ok(String::new()) }");
        assert!(output.contains("ping ()"), "{output}");
    }

    #[test]
    fn visibility_is_kept_on_both_functions() {
        let output = expand("pub fn add(a: u32) -> Result<u32, String> { Ok(a) }");
        assert!(output.contains("pub fn add (a : u32)"), "{output}");
        assert!(output.contains("pub fn __cmd__add (invoke"), "{output}");
    }

    #[test]
    fn payload_shape_can_be_overridden() {
        let output = expand_with(
            r#"payload = "object""#,
            "fn inc(n: u32) -> Result<u32, String> { Ok(n + 1) }",
        );
        assert!(output.contains("struct __RattleKitincArgs"), "{output}");
        assert!(output.contains("__cmd__inc (invoke"), "{output}");
    }

    #[test]
    fn payload_override_must_match_the_argument_count() {
        for (attr, source) in [
            (
                r#"payload = "object""#,
                "fn f() -> Result<(), String> { Ok(()) }",
            ),
            (
                r#"payload = "arg""#,
                "fn f(a: u32, b: u32) -> Result<(), String> { Ok(()) }",
            ),
            (
                r#"payload = "list""#,
                "fn f(a: u32) -> Result<(), String> { Ok(()) }",
            ),
        ] {
            assert!(try_expand(attr, source).is_err(), "{attr} on {source}");
        }
    }

    #[test]
    fn raw_passes_the_invoke_through() {
        let output = expand_with(
            "raw",
            "fn peek(invoke: Invoke) -> Result<(), String> { Ok(()) }",
        );
        assert!(output.contains("peek (invoke)"), "{output}");
        assert!(!output.contains("from_value"), "{output}");
    }

    #[test]
    fn code_defaults_to_the_short_error_name() {
        let output = expand("fn f() -> Result<(), a::b::LoadError> { Ok(()) }");
        assert!(
            output.contains("type_name :: < a :: b :: LoadError >"),
            "{output}"
        );
    }

    #[test]
    fn code_attribute_overrides_the_error_name() {
        let output = expand_with(
            r#"code = "note_not_found""#,
            "fn f() -> Result<(), a::LoadError> { Ok(()) }",
        );
        assert!(
            output.contains(r#"String :: from ("note_not_found")"#),
            "{output}"
        );
        assert!(!output.contains("type_name"), "{output}");
    }

    #[test]
    fn unsafe_and_async_are_rejected() {
        for source in [
            "unsafe fn f() -> Result<(), String> { Ok(()) }",
            "async fn f() -> Result<(), String> { Ok(()) }",
        ] {
            let err = try_expand("", source).unwrap_err().to_string();
            assert!(err.contains("cannot be"), "{err}");
        }
    }

    #[test]
    fn unknown_attribute_argument_is_rejected() {
        assert!(try_expand("nope = \"x\"", "fn f() -> Result<(), String> { Ok(()) }").is_err());
    }

    #[test]
    fn manager_argument_is_injected_not_deserialized() {
        let output = expand_with(
            "",
            "fn greet(state: &Manager, name: String) -> Result<String, String> { Ok(name) }",
        );
        // The manager is not a payload field; the call passes it from the
        // invoke the wrapper received.
        let wrapper = output.split("fn __cmd__greet").nth(1).unwrap();
        assert!(
            wrapper.contains("struct __RattleKitgreetArgs { name : String"),
            "{wrapper}"
        );
        assert!(!wrapper.contains("state :"), "{wrapper}");
        assert!(
            wrapper.contains("greet (& * __rk_manager , name)"),
            "{wrapper}"
        );
    }

    #[test]
    fn manager_alone_leaves_no_payload() {
        let output = expand_with(
            "",
            "fn who(state: &Manager) -> Result<u32, String> { Ok(0) }",
        );
        assert!(!output.contains("from_value"), "{output}");
        assert!(!output.contains("__RattleKitwhoArgs"), "{output}");
    }

    #[test]
    fn manager_by_value_is_cloned() {
        let output = expand_with(
            "",
            "fn f(state: Arc<Manager>) -> Result<u32, String> { Ok(0) }",
        );
        assert!(
            output.contains("f (:: std :: sync :: Arc :: clone (& __rk_manager))"),
            "{output}"
        );
    }

    #[test]
    fn app_handle_argument_is_injected() {
        let output = expand_with(
            "",
            "fn f(handle: &AppHandle, n: u32) -> Result<u32, String> { Ok(n) }",
        );
        assert!(
            output.contains("& * __rk_manager . state :: < :: rattlekit :: app :: AppHandle > ()"),
            "{output}"
        );
    }

    #[test]
    fn window_argument_is_injected_from_the_invoke() {
        let output = expand_with(
            "window",
            "fn f(window: &str, n: u32) -> Result<u32, String> { Ok(n) }",
        );
        assert!(output.contains("let __rk_window"), "{output}");
        assert!(output.contains("f (& __rk_window , n)"), "{output}");
        // Only `n` is a payload field; `window` is not.
        assert!(
            output.contains("struct __RattleKitfArgs { n : u32"),
            "{output}"
        );
        let owned = expand_with(
            "window",
            "fn g(window: String) -> Result<u32, String> { Ok(0) }",
        );
        assert!(owned.contains("g (__rk_window)"), "{owned}");
    }

    #[test]
    fn window_works_with_raw_and_leaves_other_arguments_alone() {
        let output = expand_with(
            "raw, window",
            "fn f(window: &str, invoke: Invoke) -> Result<u32, String> { Ok(0) }",
        );
        assert!(output.contains("f (& __rk_window , invoke)"), "{output}");
        // Without the attribute, `window` is an ordinary payload field.
        let plain = expand("fn f(window: String) -> Result<u32, String> { Ok(0) }");
        assert!(!plain.contains("__rk_window"), "{plain}");
        assert!(plain.contains("window : String"), "{plain}");
    }

    #[test]
    fn window_attribute_without_the_argument_is_an_error() {
        let err = try_expand("window", "fn f(n: u32) -> Result<u32, String> { Ok(n) }")
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs an argument named `window`"), "{err}");
    }

    #[test]
    fn window_attribute_needs_the_window_argument_and_a_string() {
        for source in [
            "fn f(label: &str) -> Result<u32, String> { Ok(0) }",
            "fn f(window: u32) -> Result<u32, String> { Ok(0) }",
        ] {
            assert!(try_expand("window", source).is_err(), "{source}");
        }
    }

    #[test]
    fn result_alias_gives_the_ok_type() {
        let output = expand("fn f() -> rattlekit::Result<u32> { Ok(0) }");
        // The error type is the alias's default, so the code is its name.
        assert!(output.contains("String :: from (\"Result\")"), "{output}");
        // A non-Result return is an error, not a silent `()`.
        assert!(try_expand("", "fn f() -> u32 { 0 }").is_err());
        assert!(try_expand("", "fn f() -> Option<u32> { None }").is_err());
    }

    #[test]
    fn anyhow_result_alias_names_the_alias_as_the_error() {
        let output = expand("fn f() -> anyhow::Result<u32> { Ok(0) }");
        assert!(output.contains("String :: from (\"Result\")"), "{output}");
    }

    #[test]
    fn generated_code_uses_the_crate_reexports() {
        let output = expand("fn add(a: u32, b: u32) -> Result<u32, String> { Ok(a + b) }");
        assert!(output.contains(":: rattlekit :: serde_json"), "{output}");
        assert!(
            output.contains(":: rattlekit :: serde :: Deserialize"),
            "{output}"
        );
        // Every serde use goes through the crate re-export: once those are
        // removed, no serde path is left.
        let outside = output
            .replace("rattlekit :: serde_json", "")
            .replace("rattlekit :: serde", "")
            // The derive's helper attribute, not a crate path.
            .replace(
                "# [serde (crate = \"::rattlekit::serde\" , deny_unknown_fields)]",
                "",
            );
        assert!(
            !outside.contains("serde"),
            "serde used outside the re-export: {output}"
        );
    }

    #[test]
    fn duplicate_command_names_are_rejected_naming_both_paths() {
        let err = expand_handler("a::get, b::get".parse().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("duplicate command `get`"), "{err}");
        assert!(err.contains("a::get"), "{err}");
        assert!(err.contains("b::get"), "{err}");
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn capability_reference_escaping_the_capabilities_dir_is_rejected() {
        // A secret beside the capabilities dir must never be embedded.
        let root =
            std::env::temp_dir().join(format!("rattlekit-macros-escape-{}", std::process::id()));
        let dir = root.join("capabilities");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(root.join("secrets.json"), "{}").unwrap();
        let config_path = root.join("rattlekit.json");
        std::fs::write(
            &config_path,
            r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t",
                "app":{"security":{"capabilities":["../secrets.json"]}}}"#,
        )
        .unwrap();
        let config = Config::from_path(&config_path).unwrap();

        let err = capabilities(&config_path, &config).unwrap_err();
        assert!(
            err.to_string().contains("must resolve under capabilities/"),
            "{err}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
