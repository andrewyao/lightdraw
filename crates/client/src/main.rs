//! The browser app: Leptos chrome around the engine's canvas.

#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod collab;
#[cfg(target_arch = "wasm32")]
mod debug;
#[cfg(target_arch = "wasm32")]
mod editor;
#[cfg(target_arch = "wasm32")]
mod store;
#[cfg(target_arch = "wasm32")]
mod usage;

#[cfg(target_arch = "wasm32")]
fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::Root);
}

// The client only runs in a browser. The host build exists so workspace-wide
// `cargo test` and `cargo clippy` cover the pure modules in `lib.rs`.
#[cfg(not(target_arch = "wasm32"))]
fn main() {}
