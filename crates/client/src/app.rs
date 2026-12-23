use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use client::camera::{Layout, QUAD, Sight};
use client::components;
use client::dimension;
use client::documents::{self, Documents, Entry, Home, Remembered};
use client::elevation::Lift;
use client::file;
use client::interaction::{Button, Event, Key, Tool};
use client::local;
use client::look::{self, FIELDS};
use client::style::{self, Edit, INK, MAX_STROKE_PX, PAPER, Swatch};
use doc::{Dimension, Profile, Tip};
use engine::{HoloParams, View};
use leptos::ev;
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{DragEvent, Element, KeyboardEvent, PointerEvent, WheelEvent};

use crate::collab::Invite;
use crate::debug;
use crate::editor::{self, Editor, Shared, Ui, available, sync};

type Sv = StoredValue<Shared, LocalStorage>;

/// Runs `f` on the editor, then refreshes the chrome with no borrow held.
fn act<R>(sv: Sv, f: impl FnOnce(&mut Editor) -> R) -> R {
    let sh = sv.get_value();
    let r = f(&mut sh.borrow_mut());
    sync(&sh);
    r
}

fn button_of(e: &PointerEvent) -> Button {
    match e.button() {
        1 => Button::Middle,
        2 => Button::Secondary,
        _ => Button::Primary,
    }
}

/// Where a canvas event is, in CSS pixels from the canvas's corner.
fn client(e: &web_sys::MouseEvent) -> [f64; 2] {
    let corner = e
        .target()
        .and_then(|t| t.dyn_into::<Element>().ok())
        .map_or([0.0; 2], |el| {
            let r = el.get_bounding_client_rect();
            [r.left(), r.top()]
        });
    [
        f64::from(e.client_x()) - corner[0],
        f64::from(e.client_y()) - corner[1],
    ]
}

fn finger(e: &PointerEvent) -> bool {
    e.pointer_type() == "touch"
}

fn typing_into(e: &KeyboardEvent) -> bool {
    e.target()
        .and_then(|t| t.dyn_into::<Element>().ok())
        .is_some_and(|el| matches!(el.tag_name().as_str(), "TEXTAREA" | "INPUT" | "SELECT"))
}

/// A prevented pointerdown moves no focus, so the focused element (an open
/// text overlay, or a panel slider or button that would swallow shortcuts)
/// is blurred by hand. The overlay's blur handler borrows the editor, so
/// this runs before any borrow.
fn blur_focus() {
    let active = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.active_element())
        .and_then(|a| a.dyn_into::<web_sys::HtmlElement>().ok());
    if let Some(a) = active {
        let _ = a.blur();
    }
}

type ToolKey = (Tool, &'static str, &'static str);

const EDIT_TOOLS: [ToolKey; 3] = [
    (Tool::Select, "Select", "V"),
    (Tool::PushPull, "Push/Pull", "U"),
    (Tool::Erase, "Eraser", "E"),
];
const SHAPE_TOOLS: [ToolKey; 6] = [
    (Tool::Draw(Profile::Rect), "Rectangle", "R"),
    (Tool::Draw(Profile::Diamond), "Diamond", "D"),
    (Tool::Draw(Profile::Ellipse), "Ellipse", "O"),
    (Tool::Draw(Profile::Hexagon), "Hexagon", "H"),
    (Tool::Draw(Profile::Triangle), "Triangle", "Y"),
    (Tool::Draw(Profile::Sphere), "Sphere", "S"),
];
const CONNECT_TOOLS: [ToolKey; 2] = [
    (Tool::Connect(Tip::Arrow), "Arrow", "A"),
    (Tool::Connect(Tip::None), "Line", "L"),
];
const TEXT_TOOLS: [ToolKey; 2] = [(Tool::Text, "Text", "T"), (Tool::Note, "Note", "N")];

fn tools() -> impl Iterator<Item = &'static ToolKey> {
    EDIT_TOOLS
        .iter()
        .chain(&SHAPE_TOOLS)
        .chain(&CONNECT_TOOLS)
        .chain(&TEXT_TOOLS)
}

fn on_key(sv: Sv, ui: Ui, e: KeyboardEvent) {
    if typing_into(&e) {
        return;
    }
    let cmd = e.meta_key() || e.ctrl_key();
    let key = e.key();
    let ev = match key.as_str() {
        "z" | "Z" if cmd && e.shift_key() => Some(Key::Redo),
        "z" | "Z" if cmd => Some(Key::Undo),
        "y" if cmd => Some(Key::Redo),
        "Escape" => Some(Key::Escape),
        "Delete" | "Backspace" => Some(Key::Delete),
        _ => None,
    };
    if let Some(k) = ev {
        e.prevent_default();
        act(sv, |ed| ed.dispatch(Event::Key(k)));
        return;
    }
    if cmd || e.alt_key() {
        return;
    }
    let view = match key.as_str() {
        "1" => Some(View::Front),
        "2" => Some(View::Right),
        "3" => Some(View::Top),
        "4" => Some(View::Back),
        "5" => Some(View::Left),
        _ => None,
    };
    if let Some(v) = view {
        e.prevent_default();
        act(sv, |ed| ed.dispatch(Event::Key(Key::View(v))));
        return;
    }
    if let Some((t, ..)) = tools().find(|(_, _, k)| k.eq_ignore_ascii_case(&key)) {
        act(sv, |ed| ed.set_tool(*t));
        return;
    }
    match key.as_str() {
        " " => {
            e.prevent_default();
            sv.with_value(|sh| sh.borrow_mut().space = true);
        }
        "]" => act(sv, |ed| ed.lift(Lift::By(1))),
        "[" => act(sv, |ed| ed.lift(Lift::By(-1))),
        "f" | "F" => act(sv, |ed| ed.toggle_floors()),
        "q" | "Q" => act(sv, |ed| ed.enlarge_active()),
        "PageUp" => {
            e.prevent_default();
            act(sv, |ed| ed.step_floor(true));
        }
        "PageDown" => {
            e.prevent_default();
            act(sv, |ed| ed.step_floor(false));
        }
        "g" | "G" => ui.lab.update(|v| *v = !*v),
        "k" | "K" => ui.library.update(|v| *v = !*v),
        _ => {}
    }
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// Points the hash at a document, or at the list with `""`. The
/// `hashchange` listener in `Root` reloads into it.
fn go(id: &str) {
    if let Some(w) = web_sys::window() {
        let _ = w.location().set_hash(id);
    }
}

/// Stores `bytes` as a new document and opens it. `error` gets the reason
/// when they cannot be stored.
fn create(name: String, bytes: Vec<u8>, error: RwSignal<Option<String>>) {
    error.set(None);
    spawn_local(async move {
        match editor::create(&name, &bytes).await {
            Ok(id) => {
                crate::usage::track("document_created");
                go(&id);
            }
            Err(why) => error.set(Some(why.into())),
        }
    });
}

const UNTITLED: &str = "Untitled";

/// The document the hash names, or the document list with no hash. Every
/// hash change reloads the page into the new one.
#[component]
pub fn Root() -> impl IntoView {
    let hash = web_sys::window()
        .and_then(|w| w.location().hash().ok())
        .unwrap_or_default();
    let hash_change = window_event_listener(ev::hashchange, move |_| {
        if let Some(w) = web_sys::window() {
            let _ = w.location().reload();
        }
    });
    on_cleanup(move || hash_change.remove());
    let id = documents::id_from_hash(&hash);
    match id {
        None => view! { <Picker/> }.into_any(),
        Some(id) => {
            let mut docs = editor::load_documents();
            docs.open(&id, now());
            editor::save_documents(&docs);
            crate::usage::track("session_started");
            let label = docs
                .get(&id)
                .map_or_else(|| id.clone(), |e| e.label().to_owned());
            let home = docs.home(&id);
            let remembered = docs.remembered(&id);
            view! { <App id label home remembered/> }.into_any()
        }
    }
}

/// Asks what kind of document to make, and makes it.
#[component]
fn NewDocument(error: RwSignal<Option<String>>) -> impl IntoView {
    let card = move |d: Dimension, id: &'static str, title: &'static str, about: &'static str| {
        view! {
            <button
                class="card"
                data-testid=id
                on:click=move |_| create(UNTITLED.into(), local::blank(d), error)
            >
                <b>{title}</b>
                <small>{about}</small>
            </button>
        }
    };
    view! {
        <h3>"New document"</h3>
        <div class="cards">
            {card(Dimension::Two, "create-2d", "2D", "A blank flat canvas. You can convert it to 3D later.")}
            {card(Dimension::Three, "create-3d", "3D", "Top, front, right, and 3D views. It can't become 2D.")}
        </div>
        {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
    }
}

/// Opens a `.lightdraw` file as a new document. The file input has no type
/// filter: iOS greys out files whose extension it does not know.
#[component]
fn Import(error: RwSignal<Option<String>>) -> impl IntoView {
    let input = NodeRef::<html::Input>::new();
    let chosen = move |_| {
        let Some(el) = input.get_untracked() else {
            return;
        };
        let Some(f) = el.files().and_then(|fs| fs.get(0)) else {
            return;
        };
        // So choosing the same file again is a change.
        el.set_value("");
        error.set(None);
        spawn_local(async move {
            let Ok(buf) = JsFuture::from(f.array_buffer()).await else {
                error.set(Some("That file could not be read.".into()));
                return;
            };
            match file::import(&js_sys::Uint8Array::new(&buf).to_vec()) {
                Ok(bytes) => create(file::document_name(&f.name()).into(), bytes, error),
                Err(why) => error.set(Some(why.to_string())),
            }
        });
    };
    view! {
        <input node_ref=input type="file" hidden data-testid="import-file" on:change=chosen/>
        <button
            class="import"
            data-testid="import"
            on:click=move |_| {
                if let Some(el) = input.get_untracked() {
                    el.click();
                }
            }
        >
            "Import a file\u{2026}"
        </button>
    }
}

/// Create a document, or open one this browser has opened before.
#[component]
fn Picker() -> impl IntoView {
    let docs = RwSignal::new(editor::load_documents());
    let renaming = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let change = move |f: &dyn Fn(&mut Documents)| {
        docs.update(|d| f(d));
        editor::save_documents(&docs.get_untracked());
    };
    let row = move |e: Entry| {
        let id = e.id.clone();
        let (open_id, rename_id, edit_id, forget_id) =
            (id.clone(), id.clone(), id.clone(), id.clone());
        let editing = move || renaming.get().as_deref() == Some(edit_id.as_str());
        let opened = js_sys::Date::new(&e.opened.into())
            .to_locale_string("default", &JsValue::UNDEFINED)
            .as_string()
            .unwrap_or_default();
        let label = e.label().to_owned();
        let name = e.name.clone();
        view! {
            <li data-testid="document">
                <Show
                    when=editing.clone()
                    fallback=move || {
                        let open_id = open_id.clone();
                        view! {
                            <button class="open" on:click=move |_| go(&open_id)>
                                <b>{label.clone()}</b>
                                <small>{format!("#{} · {}", open_id, opened)}</small>
                            </button>
                        }
                    }
                >
                    {
                        let rename_id = rename_id.clone();
                        let input = NodeRef::<html::Input>::new();
                        Effect::new(move |_| {
                            if let Some(el) = input.get() {
                                let _ = el.focus();
                                el.select();
                            }
                        });
                        view! {
                            <input
                                node_ref=input
                                data-testid="rename"
                                value=name.clone()
                                on:keydown=move |k: KeyboardEvent| match k.key().as_str() {
                                    "Enter" => {
                                        let v = event_target_value(&k);
                                        change(&|d| d.rename(&rename_id, &v));
                                        renaming.set(None);
                                    }
                                    "Escape" => renaming.set(None),
                                    _ => {}
                                }
                            />
                        }
                    }
                </Show>
                <button
                    title="Rename in this browser"
                    on:click={
                        let id = id.clone();
                        move |_| renaming.set(Some(id.clone()))
                    }
                >
                    "Rename"
                </button>
                <button
                    title="Remove from this browser's list. The document itself stays."
                    on:click=move |_| change(&|d| d.forget(&forget_id))
                >
                    "Forget"
                </button>
            </li>
        }
    };
    view! {
        <main class="picker" data-testid="picker">
            <div class="panel">
                <h2>"lightdraw"</h2>
                <NewDocument error/>
                <Import error/>
                <Show when=move || !docs.with(|d| d.recent().is_empty())>
                    <h4>"Opened in this browser"</h4>
                </Show>
                <ul>{move || docs.with(Documents::recent).into_iter().map(row).collect_view()}</ul>
            </div>
        </main>
    }
}

/// The open document's name. Click it to rename; Enter or leaving the
/// field keeps the new name, Escape drops it.
#[component]
fn DocumentName(id: String, label: String) -> impl IntoView {
    let id = StoredValue::new(id);
    let label = RwSignal::new(label);
    let editing = RwSignal::new(false);
    let input = NodeRef::<html::Input>::new();
    Effect::new(move |_| {
        if let Some(el) = input.get() {
            let _ = el.focus();
            el.select();
        }
    });
    let commit = move |v: String| {
        if !editing.get_untracked() {
            return;
        }
        editing.set(false);
        let id = id.get_value();
        let mut docs = editor::load_documents();
        docs.rename(&id, &v);
        editor::save_documents(&docs);
        if let Some(e) = docs.get(&id) {
            label.set(e.label().to_owned());
        }
    };
    view! {
        <Show
            when=move || editing.get()
            fallback=move || {
                view! {
                    <button
                        class="name"
                        data-testid="document-name"
                        title="Rename"
                        on:click=move |_| editing.set(true)
                    >
                        {move || label.get()}
                    </button>
                }
            }
        >
            <input
                node_ref=input
                class="name"
                data-testid="document-rename"
                value=label.get_untracked()
                on:keydown=move |k: KeyboardEvent| match k.key().as_str() {
                    "Enter" => commit(event_target_value(&k)),
                    "Escape" => editing.set(false),
                    _ => {}
                }
                on:blur=move |e| commit(event_target_value(&e))
            />
        </Show>
    }
}

#[component]
fn App(id: String, label: String, home: Home, remembered: Remembered) -> impl IntoView {
    let ui = Ui::new(editor::load_look());
    let sh: Shared = Rc::new(RefCell::new(Editor::new(ui, id.clone(), home, remembered)));
    let sv: Sv = StoredValue::new_local(sh);
    let canvas = NodeRef::<html::Canvas>::new();
    let overlay = NodeRef::<html::Div>::new();
    let started = StoredValue::new(false);
    let creating = RwSignal::new(false);
    // A narrow screen folds the document's actions behind a button.
    let menu = RwSignal::new(false);

    Effect::new(move |_| {
        let (Some(el), Some(ov)) = (canvas.get(), overlay.get()) else {
            return;
        };
        if started.get_value() {
            return;
        }
        started.set_value(true);
        let sh = sv.get_value();
        {
            let mut ed = sh.borrow_mut();
            let dpr = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio());
            let w = (f64::from(el.client_width()) * dpr).max(1.0) as u32;
            let h = (f64::from(el.client_height()) * dpr).max(1.0) as u32;
            el.set_width(w);
            el.set_height(h);
            ed.size = [w, h];
            ed.dpr = dpr;
            ed.canvas = Some(el.clone());
            ed.overlay = Some(Element::from(ov));
        }
        let gpu_sh = sh.clone();
        spawn_local(async move {
            match engine::Gpu::from_canvas(el).await {
                Ok(gpu) => {
                    gpu_sh.borrow_mut().gpu = Some(gpu);
                    ui.gpu.set("GPU ready".into());
                }
                Err(e) => ui.gpu.set(format!("GPU unavailable: {e}")),
            }
        });
        editor::open(&sh);
        debug::install(&sh);
        editor::animate(sh);
    });

    let keys = window_event_listener(ev::keydown, move |e| on_key(sv, ui, e));
    let keys_up = window_event_listener(ev::keyup, move |e: KeyboardEvent| {
        if e.key() == " " {
            sv.with_value(|sh| sh.borrow_mut().space = false);
        }
    });
    // A hidden page may never draw another frame, so the debounced save
    // would not run.
    let hidden = window_event_listener_untyped("visibilitychange", move |_| {
        let hidden = web_sys::window()
            .and_then(|w| w.document())
            .is_some_and(|d| d.hidden());
        if hidden {
            sv.with_value(|sh| editor::save(sh, None));
        }
    });
    // A page kept in the back-forward cache would hold its socket open, and
    // a doorbell nobody can answer stalls everyone who rings it.
    let leaving = window_event_listener_untyped("pagehide", move |_| {
        sv.with_value(|sh| {
            editor::save(sh, None);
            editor::hang_up(sh);
        });
    });
    let back = window_event_listener(ev::pageshow, move |e| {
        if e.persisted() {
            sv.with_value(editor::resume);
        }
    });
    on_cleanup(move || {
        keys.remove();
        keys_up.remove();
        hidden.remove();
        leaving.remove();
        back.remove();
    });

    Effect::new(move |_| editor::save_look(&ui.holo.get()));

    view! {
        <main class="app">
            <div class="viewport">
            <canvas
                node_ref=canvas
                class="stage"
                // Chrome aims a finger near the canvas's edge at the button
                // beside it, unless the canvas listens for clicks too.
                on:click=|_| ()
                on:pointerdown=move |e: PointerEvent| {
                    e.prevent_default();
                    blur_focus();
                    menu.set(false);
                    if let Some(t) = e.target().and_then(|t| t.dyn_into::<Element>().ok()) {
                        let _ = t.set_pointer_capture(e.pointer_id());
                    }
                    let b = button_of(&e);
                    if finger(&e) {
                        act(sv, |ed| {
                            let g = ed.touches.down(e.pointer_id(), client(&e));
                            ed.touch(g);
                        });
                        return;
                    }
                    act(sv, |ed| {
                        ed.finger = false;
                        let p = ed.pointer(client(&e), e.shift_key());
                        ed.dispatch(Event::Down(b, p));
                    });
                }
                on:pointermove=move |e: PointerEvent| {
                    act(sv, |ed| {
                        if finger(&e) {
                            let g = ed.touches.moved(e.pointer_id(), client(&e));
                            ed.touch(g);
                            return;
                        }
                        ed.finger = false;
                        let p = ed.pointer(client(&e), e.shift_key());
                        ed.dispatch(Event::Move(p));
                    });
                }
                on:pointerup=move |e: PointerEvent| {
                    act(sv, |ed| {
                        if finger(&e) {
                            let g = ed.touches.up(e.pointer_id(), client(&e), e.time_stamp());
                            ed.touch(g);
                            return;
                        }
                        let p = ed.pointer(client(&e), e.shift_key());
                        ed.dispatch(Event::Up(p));
                    });
                }
                on:pointercancel=move |e: PointerEvent| {
                    act(sv, |ed| {
                        if finger(&e) {
                            let g = ed.touches.cancelled(e.pointer_id());
                            ed.touch(g);
                        } else {
                            ed.cancel();
                        }
                    });
                }
                on:dblclick=move |e: web_sys::MouseEvent| {
                    act(sv, |ed| {
                        // `Touches` finds double taps itself.
                        if ed.finger {
                            return;
                        }
                        let p = ed.pointer(client(&e), e.shift_key());
                        ed.dispatch(Event::DoubleClick(p));
                    });
                }
                on:contextmenu=move |e: web_sys::MouseEvent| e.prevent_default()
                on:wheel=move |e: WheelEvent| {
                    e.prevent_default();
                    let scale = if e.delta_mode() == 1 { 16.0 } else { 1.0 };
                    act(sv, |ed| {
                        let px = ed.wheel_at(client(&e));
                        ed.dispatch(Event::Wheel { px, delta: e.delta_y() * scale });
                    });
                }
                on:dragover=move |e: DragEvent| e.prevent_default()
                on:drop=move |e: DragEvent| {
                    e.prevent_default();
                    let key = e.data_transfer().and_then(|d| d.get_data("text/plain").ok());
                    if let Some(key) = key {
                        act(sv, |ed| ed.place(&key, Some(client(&e))));
                    }
                }
            ></canvas>
            <div node_ref=overlay class="overlay"></div>
            <PaneButtons sv ui/>
            <TextEditor sv ui/>
            </div>
            <div class="tools">
                <Toolbar sv ui/>
                <ShapePalette sv ui/>
            </div>
            <aside class="room" data-testid="room">
                <div class="bar">
                    <button data-testid="documents" title="Back to the document list" on:click=move |_| go("")>
                        "Documents"
                    </button>
                    <DocumentName id=id.clone() label/>
                    <span class="status" data-testid="status">{move || ui.status.get()}</span>
                    <button
                        class="more"
                        data-testid="more"
                        aria-label="More"
                        aria-expanded=move || menu.get().to_string()
                        on:click=move |_| menu.update(|m| *m = !*m)
                    >
                        "\u{22ef}"
                    </button>
                </div>
                <div class="extra" class:open=move || menu.get()>
                    <button
                        data-testid="new-document"
                        title="Start a new document"
                        on:click=move |_| {
                            menu.set(false);
                            creating.set(true);
                        }
                    >
                        "New"
                    </button>
                    {move || match ui.invite.get() {
                        Some(Invite::Start) => view! {
                            <button
                                data-testid="invite"
                                title="Copy this document's link; when someone opens it, edit together"
                                on:click=move |_| sv.with_value(editor::invite)
                            >
                                "Invite"
                            </button>
                        }
                        .into_any(),
                        Some(Invite::Stop) => view! {
                            <button
                                data-testid="stop-inviting"
                                title="Stop letting people in and keep editing this copy alone"
                                on:click=move |_| sv.with_value(editor::stop_inviting)
                            >
                                "Stop inviting"
                            </button>
                        }
                        .into_any(),
                        None => ().into_any(),
                    }}
                    <Convert sv ui/>
                    <button
                        data-testid="export"
                        title="Download this document as a .lightdraw file"
                        disabled=move || ui.dimension.get().is_none()
                        on:click=move |_| sv.with_value(editor::export)
                    >
                        "Export"
                    </button>
                    <span class="stats">
                        <span data-testid="gpu-status">{move || ui.gpu.get()}</span>
                        <span class="perf" data-testid="perf">{move || {
                            let perf = ui.perf.get();
                            if perf.is_empty() { perf } else { format!(" · {perf}") }
                        }}</span>
                    </span>
                <ul class="peers">
                    {move || {
                        ui.peers
                            .get()
                            .into_iter()
                            .map(|p| {
                                let label = if p.me {
                                    format!("you ({})", p.id)
                                } else {
                                    format!("peer {}", p.id)
                                };
                                view! {
                                    <li style=format!("color: hsl({:.0},95%,72%)", p.hue)>
                                        {label}
                                    </li>
                                }
                            })
                            .collect_view()
                    }}
                </ul>
                </div>
            </aside>
            <Show when=move || ui.library.get()>
                <Library sv ui/>
            </Show>
            <Show when=move || creating.get()>
                <NewDialog open=creating/>
            </Show>
            <Show when=move || ui.lab.get() && ui.layout.get().deep()>
                <LookLab ui/>
            </Show>
            <Show when=move || ui.style.get().is_some() || ui.elevation.get().is_some()>
                <StylePanel sv ui/>
            </Show>
        </main>
    }
}

/// The editor's New: the same question as the document list, over the canvas.
#[component]
fn NewDialog(open: RwSignal<bool>) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let keys = window_event_listener(ev::keydown, move |e: KeyboardEvent| {
        if e.key() == "Escape" {
            open.set(false);
        }
    });
    on_cleanup(move || keys.remove());
    view! {
        <div class="scrim" on:click=move |_| open.set(false)>
            <div
                class="panel dialog"
                role="dialog"
                aria-modal="true"
                aria-label="New document"
                data-testid="new-dialog"
                on:click=move |e| e.stop_propagation()
            >
                <NewDocument error/>
                <button on:click=move |_| open.set(false)>"Cancel"</button>
            </div>
        </div>
    }
}

/// Turns a 2D document into a 3D one, after saying it cannot be undone.
#[component]
fn Convert(sv: Sv, ui: Ui) -> impl IntoView {
    let asking = RwSignal::new(false);
    let two = move || ui.dimension.get() == Some(Dimension::Two);
    view! {
        <Show when=two>
            <Show
                when=move || asking.get()
                fallback=move || view! {
                    <button
                        data-testid="convert"
                        title="Give this document depth, for everyone in it"
                        on:click=move |_| asking.set(true)
                    >
                        "Convert to 3D"
                    </button>
                }
            >
                <span class="confirm">
                    "Can't be undone. "
                    <button
                        data-testid="convert-confirm"
                        on:click=move |_| act(sv, |ed| ed.convert())
                    >
                        "Convert"
                    </button>
                    <button on:click=move |_| asking.set(false)>"Cancel"</button>
                </span>
            </Show>
        </Show>
    }
}

/// Quad's enlarge buttons, each in its pane's corner nearest the middle, or
/// the one that shrinks an enlarged pane.
#[component]
fn PaneButtons(sv: Sv, ui: Ui) -> impl IntoView {
    const CORNERS: [&str; 4] = ["top left", "top right", "bottom left", "bottom right"];
    let button = move |sight: Sight, class: String, label: String, icon: &'static str| {
        view! {
            <button
                class=class
                data-testid="pane-size"
                title=format!("{label} (Q)")
                aria-label=label
                on:click=move |_| act(sv, |ed| ed.enlarge(sight))
            >
                {icon}
            </button>
        }
    };
    move || match ui.layout.get() {
        Layout::Sheet => ().into_any(),
        Layout::Quad { enlarged: None } => QUAD
            .into_iter()
            .zip(CORNERS)
            .map(|(s, corner)| {
                button(
                    s,
                    format!("pane-size {corner}"),
                    format!("Enlarge {}", s.label()),
                    "\u{2922}",
                )
            })
            .collect_view()
            .into_any(),
        Layout::Quad { enlarged: Some(s) } => button(
            s,
            "pane-size all".into(),
            "Show all four views".into(),
            "\u{229e}",
        )
        .into_any(),
    }
}

#[component]
fn Toolbar(sv: Sv, ui: Ui) -> impl IntoView {
    let key = move |k: Key| move |_| act(sv, |ed| ed.dispatch(Event::Key(k)));
    view! {
        <nav class="toolbar">
            <Show when=move || ui.layout.get().deep()>
                <div class="group" data-testid="group-view">
                    <span class="caption">"View"</span>
                    <div class="row">
                        <button
                            class:on=move || ui.floor.get().is_some()
                            title="Prototype B: stacked floors (F, PageUp/PageDown)"
                            on:click=move |_| act(sv, |ed| ed.toggle_floors())
                        >
                            {move || match ui.floor.get() {
                                Some(l) => format!("Floors: {l}"),
                                None => "Floors".into(),
                            }}
                        </button>
                    </div>
                </div>
            </Show>
            <div class="group" data-testid="group-edit">
                <span class="caption">"Edit"</span>
                <div class="row">
                    <ToolButtons sv ui tools=&EDIT_TOOLS/>
                </div>
            </div>
            <div class="group" data-testid="group-connect">
                <span class="caption">"Connect"</span>
                <div class="row">
                    <ToolButtons sv ui tools=&CONNECT_TOOLS/>
                </div>
            </div>
            <div class="group" data-testid="group-text">
                <span class="caption">"Text"</span>
                <div class="row">
                    <ToolButtons sv ui tools=&TEXT_TOOLS/>
                </div>
            </div>
            <div class="group" data-testid="group-history">
                <span class="caption">"History"</span>
                <div class="row">
                    <button title="Undo (Cmd/Ctrl+Z)" on:click=key(Key::Undo)>
                        "Undo"
                        <kbd>"⌘Z"</kbd>
                    </button>
                    <button title="Redo (Shift+Cmd/Ctrl+Z)" on:click=key(Key::Redo)>
                        "Redo"
                        <kbd>"⇧⌘Z"</kbd>
                    </button>
                    <Show when=move || { ui.selected.get() > 0 }>
                        <button
                            data-testid="delete"
                            title="Delete the selection (Delete)"
                            on:click=key(Key::Delete)
                        >
                            "Delete"
                        </button>
                    </Show>
                </div>
            </div>
            <div class="group" data-testid="group-panels">
                <span class="caption">"Panels"</span>
                <div class="row">
                    <button
                        class:on=move || ui.library.get()
                        title="Components (K)"
                        on:click=move |_| ui.library.update(|v| *v = !*v)
                    >
                        "Library"
                    </button>
                    <button
                        class:on=move || ui.lab.get()
                        style:display=move || (!ui.layout.get().deep()).then_some("none")
                        title="Look lab (G)"
                        on:click=move |_| ui.lab.update(|v| *v = !*v)
                    >
                        "Look lab"
                    </button>
                </div>
            </div>
        </nav>
    }
}

/// One button per tool, hidden when the layout has no pane it works in.
#[component]
fn ToolButtons(sv: Sv, ui: Ui, tools: &'static [ToolKey]) -> impl IntoView {
    tools
        .iter()
        .map(|&(t, label, k)| {
            view! {
                <button
                    class:on=move || ui.tool.get() == t
                    style:display=move || (!available(t, ui.layout.get())).then_some("none")
                    title=format!("{label} ({k})")
                    on:click=move |_| act(sv, |ed| ed.set_tool(t))
                >
                    {label}
                    <kbd>{k}</kbd>
                </button>
            }
        })
        .collect_view()
}

/// The shape tools as a column of icons pinned to the left edge.
#[component]
fn ShapePalette(sv: Sv, ui: Ui) -> impl IntoView {
    let buttons = SHAPE_TOOLS
        .iter()
        .map(|&(t, label, k)| {
            let Tool::Draw(profile) = t else {
                unreachable!("SHAPE_TOOLS holds only draw tools")
            };
            view! {
                <button
                    class:on=move || ui.tool.get() == t
                    style:display=move || (!available(t, ui.layout.get())).then_some("none")
                    title=format!("{label} ({k})")
                    aria-label=label
                    on:click=move |_| act(sv, |ed| ed.set_tool(t))
                >
                    <svg viewBox="0 0 20 20" inner_html=shape_icon(profile)></svg>
                    <kbd>{k}</kbd>
                </button>
            }
        })
        .collect_view();
    view! { <nav class="palette" data-testid="palette">{buttons}</nav> }
}

/// SVG outline of a profile in a 20 by 20 box, drawn in the button's colour.
fn shape_icon(profile: Profile) -> &'static str {
    match profile {
        Profile::Rect => r#"<rect x="3" y="5" width="14" height="10"/>"#,
        Profile::Diamond => r#"<polygon points="10,2.5 17.5,10 10,17.5 2.5,10"/>"#,
        Profile::Ellipse => r#"<ellipse cx="10" cy="10" rx="7.5" ry="5.5"/>"#,
        Profile::Hexagon => {
            r#"<polygon points="2.5,10 6.2,3.5 13.8,3.5 17.5,10 13.8,16.5 6.2,16.5"/>"#
        }
        Profile::Triangle => r#"<polygon points="10,3 17.5,16.5 2.5,16.5"/>"#,
        Profile::Sphere => {
            r#"<circle cx="10" cy="10" r="7.5"/><path d="M2.5,10 A7.5,2.6 0 0 0 17.5,10"/><path d="M2.5,10 A7.5,2.6 0 0 1 17.5,10" stroke-dasharray="1.5 1.5" opacity="0.5"/>"#
        }
    }
}

#[component]
fn TextEditor(sv: Sv, ui: Ui) -> impl IntoView {
    let area = NodeRef::<html::Textarea>::new();
    Effect::new(move |_| {
        if let Some(t) = area.get() {
            let _ = t.focus();
        }
    });
    let flush_later = move || {
        set_timeout(
            move || act(sv, |ed| ed.flush_text()),
            Duration::from_millis(120),
        );
    };
    move || {
        ui.text.get().map(|t| {
            view! {
                <textarea
                    node_ref=area
                    class="text-edit"
                    data-testid="text-edit"
                    style=format!(
                        "left:{}px;top:{}px;width:{}px;height:{}px",
                        t.left,
                        t.top,
                        t.width,
                        t.height,
                    )
                    prop:value=t.value.clone()
                    on:input=move |e| {
                        let v = event_target_value(&e);
                        let composing = sv.with_value(|sh| sh.borrow().composing);
                        if !composing && act(sv, |ed| ed.typed(v)) {
                            flush_later();
                        }
                    }
                    on:compositionstart=move |_| {
                        sv.with_value(|sh| sh.borrow_mut().composing = true)
                    }
                    on:compositionend=move |e| {
                        let v = event_target_value(&e);
                        act(sv, |ed| {
                            ed.composing = false;
                            ed.typed(v);
                            ed.flush_text();
                        });
                    }
                    on:blur=move |_| {
                        act(sv, |ed| {
                            ed.flush_text();
                            ed.dispatch(Event::TextDone);
                        })
                    }
                    on:keydown=move |e: KeyboardEvent| {
                        e.stop_propagation();
                        let done = (e.key() == "Enter" && !e.shift_key()) || e.key() == "Escape";
                        if done && !e.is_composing() {
                            e.prevent_default();
                            if let Some(t) = area.get_untracked() {
                                let _ = t.blur();
                            }
                        }
                    }
                ></textarea>
            }
        })
    }
}

/// A panel's title, with a close button.
#[component]
fn PanelHead(title: &'static str, open: RwSignal<bool>) -> impl IntoView {
    view! {
        <div class="head">
            <h3>{title}</h3>
            <button
                class="close"
                aria-label=format!("Close {title}")
                on:click=move |_| open.set(false)
            >
                "\u{00d7}"
            </button>
        </div>
    }
}

#[component]
fn Library(sv: Sv, ui: Ui) -> impl IntoView {
    let item = move |key: String, name: String| {
        let drag_key = key.clone();
        view! {
            <li
                draggable="true"
                title="Click to place at the middle of the view, or drag onto the canvas"
                on:dragstart=move |e: DragEvent| {
                    if let Some(d) = e.data_transfer() {
                        let _ = d.set_data("text/plain", &drag_key);
                    }
                }
                on:click=move |_| act(sv, |ed| ed.place(&key, None))
            >
                {name}
            </li>
        }
    };
    let builtins = move || {
        let deep = ui.layout.get().deep();
        components::builtins()
            .into_iter()
            .enumerate()
            .filter(|(_, d)| deep || dimension::flat_def(d))
            .map(|(i, d)| item(format!("builtin:{i}"), d.name))
            .collect_view()
    };
    let room = move || {
        ui.rev.get();
        sv.with_value(|sh| components::room(sh.borrow().doc()))
            .into_iter()
            .enumerate()
            .map(|(i, (_, name))| item(format!("room:{i}"), name))
            .collect_view()
    };
    let save = move |_| {
        let name = web_sys::window()
            .and_then(|w| {
                w.prompt_with_message_and_default("Component name", "Component")
                    .ok()
                    .flatten()
            })
            .filter(|n| !n.trim().is_empty());
        if let Some(name) = name {
            act(sv, |ed| ed.save_component(name.trim()));
        }
    };
    view! {
        <section class="panel library" data-testid="library">
            <PanelHead title="Components" open=ui.library/>
            <button disabled=move || ui.selected.get() == 0 on:click=save>
                "Save selection as component"
            </button>
            <h4>"Built-in"</h4>
            <ul>{builtins}</ul>
            <h4>"In this document"</h4>
            <ul>{room}</ul>
        </section>
    }
}

/// Applies `edit` on commit, then gives focus back to the canvas so the
/// keyboard shortcuts keep working.
fn commit(sv: Sv, e: &leptos::ev::Event, edit: Option<Edit>) {
    if let Some(edit) = edit {
        act(sv, |ed| ed.restyle(edit));
    }
    if let Some(t) = e
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = t.blur();
    }
}

/// One row of palette swatches. The one matching `current` is marked.
#[component]
fn Swatches(
    sv: Sv,
    label: &'static str,
    palette: [Swatch; 11],
    current: impl Fn() -> [u8; 3] + Copy + Send + Sync + 'static,
    edit: fn([u8; 3]) -> Edit,
) -> impl IntoView {
    view! {
        <div class="swatches" data-testid=format!("{}-palette", label.to_lowercase())>
            <span>{label}</span>
            <div class="row">
                {palette
                    .into_iter()
                    .map(|(name, c)| {
                        view! {
                            <button
                                class="swatch"
                                class:on=move || current() == c
                                title=name
                                aria-label=format!("{label}: {name}")
                                style:background=style::hex(c)
                                on:click=move |e| commit(sv, &e, Some(edit(c)))
                            ></button>
                        }
                    })
                    .collect_view()}
            </div>
        </div>
    }
}

#[component]
fn StylePanel(sv: Sv, ui: Ui) -> impl IntoView {
    // A narrow screen shows only the toggle until it is pressed, so a
    // selection does not cover the canvas.
    let open = RwSignal::new(false);
    // The Show unmounts the panel after `ui.style` turns None, and a child
    // may re-run in between.
    let now = move || ui.style.get().unwrap_or_default();
    let number = move |e: &leptos::ev::Event| event_target_value(e).parse::<u8>().ok();
    view! {
        <section class="panel style" class:open=move || open.get() data-testid="style">
            <button
                class="toggle"
                data-testid="style-toggle"
                aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|o| *o = !*o)
            >
                {move || if open.get() { "Style \u{25be}" } else { "Style \u{25b4}" }}
            </button>
            <Show when=move || ui.elevation.get().is_some()>
            <label class="slider">
                <span title="Height above the ground, in cells. [ and ] nudge it.">
                    "Elevation"
                </span>
                <input
                    type="number"
                    data-testid="elevation"
                    min="0"
                    step="1"
                    prop:value=move || ui.elevation.get().unwrap_or_default().to_string()
                    on:change=move |e| {
                        if let Ok(h) = event_target_value(&e).trim().parse::<i32>() {
                            act(sv, |ed| ed.lift(Lift::To(h)));
                        }
                        commit(sv, &e, None);
                    }
                />
                <output>"cells"</output>
            </label>
            </Show>
            <Show when=move || ui.style.get().is_some()>
            <h3>"Style"</h3>
            <Swatches sv label="Text" palette=INK current=move || now().text edit=Edit::Text/>
            <Swatches sv label="Border" palette=INK current=move || now().stroke edit=Edit::Stroke/>
            <label class="slider">
                <span>"Thickness"</span>
                <input
                    type="range"
                    data-testid="stroke-width"
                    min="0"
                    max=MAX_STROKE_PX
                    step="1"
                    prop:value=move || now().stroke_px.to_string()
                    on:change=move |e| commit(sv, &e, number(&e).map(Edit::StrokeWidth))
                />
                <output>{move || format!("{} px", now().stroke_px)}</output>
            </label>
            <Swatches sv label="Background" palette=PAPER current=move || now().fill edit=Edit::Fill/>
            <label class="slider">
                <span>"Opacity"</span>
                <input
                    type="range"
                    data-testid="fill-alpha"
                    min="0"
                    max="255"
                    step="1"
                    prop:value=move || now().fill_alpha.to_string()
                    on:change=move |e| commit(sv, &e, number(&e).map(Edit::FillAlpha))
                />
                <output>
                    {move || format!("{:.0}%", f64::from(now().fill_alpha) / 2.55)}
                </output>
            </label>
            </Show>
        </section>
    }
}

#[component]
fn LookLab(ui: Ui) -> impl IntoView {
    let copy = move |_| {
        let text = look::to_ron(&ui.holo.get_untracked());
        if let Some(w) = web_sys::window() {
            let _ = w.navigator().clipboard().write_text(&text);
        }
    };
    view! {
        <section class="panel lab" data-testid="look-lab">
            <PanelHead title="Look lab" open=ui.lab/>
            <div class="presets">
                {HoloParams::presets()
                    .into_iter()
                    .map(|(name, p)| {
                        view! { <button on:click=move |_| ui.holo.set(p)>{name}</button> }
                    })
                    .collect_view()}
            </div>
            {FIELDS
                .iter()
                .map(|f| {
                    let f = *f;
                    view! {
                        <label class="slider">
                            <span>{f.name}</span>
                            <input
                                type="range"
                                min=f.min
                                max=f.max
                                step=(f.max - f.min) / 200.0
                                prop:value=move || (f.get)(&ui.holo.get()).to_string()
                                on:input=move |e| {
                                    if let Ok(v) = event_target_value(&e).parse::<f32>() {
                                        ui.holo.update(|p| (f.set)(p, v));
                                    }
                                }
                            />
                            <output>{move || format!("{:.3}", (f.get)(&ui.holo.get()))}</output>
                        </label>
                    }
                })
                .collect_view()}
            <button on:click=copy>"Copy as RON"</button>
        </section>
    }
}
