//! The sync shell: the replica that outlives every connection, and the link
//! that settles its edits.
//!
//! A server document's link is one WebSocket per attempt carrying binary
//! `doc` frames. The first frame on each socket is the server's Welcome. The
//! first ever Welcome builds the replica (`join`); later ones adopt the server
//! state and resend what is still queued (`rejoin`). Nothing is sent before it.
//!
//! A browser document's link is a `LocalRoom` in this tab, restored from and
//! saved to IndexedDB. It never opens a socket.

use std::rc::Rc;

use client::documents::Home;
use client::local::LocalRoom;
use doc::{Change, Edit, Frame, Presence, Reject, Replica, Update, WireError};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{BinaryType, MessageEvent, WebSocket};

use crate::store::Store;

/// `ws(s)://<this page's host><this page's directory>ws/<room>`, so the app
/// works under a path prefix such as `/draw/`.
pub fn url(room: &str) -> String {
    let loc = web_sys::window().expect("window").location();
    let scheme = match loc.protocol().as_deref() {
        Ok("https:") => "wss",
        _ => "ws",
    };
    let host = loc.host().unwrap_or_else(|_| "localhost:8080".into());
    let path = loc.pathname().unwrap_or_default();
    format!("{scheme}://{host}{}ws/{room}", dir(&path))
}

/// Everything up to and including the last `/`.
fn dir(path: &str) -> &str {
    path.rfind('/').map_or("/", |i| &path[..=i])
}

/// What one Welcome or server frame did.
#[derive(Debug)]
pub enum Got {
    /// The replica was built or rebuilt from a Welcome. Rebuild everything.
    Welcome,
    Update(Update),
}

/// A live socket and the handlers that keep it pumping.
#[allow(dead_code, reason = "the closures must live as long as the socket")]
#[derive(Debug)]
pub struct Socket {
    ws: WebSocket,
    on_open: Closure<dyn FnMut()>,
    on_message: Closure<dyn FnMut(MessageEvent)>,
    on_close: Closure<dyn FnMut()>,
}

impl Socket {
    /// Opens a socket. `frame` gets every binary message; `opened` and
    /// `closed` fire once each.
    pub fn open(
        url: &str,
        opened: Rc<dyn Fn()>,
        frame: Rc<dyn Fn(Vec<u8>)>,
        closed: Rc<dyn Fn()>,
    ) -> Option<Socket> {
        let ws = WebSocket::new(url).ok()?;
        ws.set_binary_type(BinaryType::Arraybuffer);
        let on_open = Closure::<dyn FnMut()>::new(move || opened());
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
            if let Ok(buf) = e.data().dyn_into::<js_sys::ArrayBuffer>() {
                frame(js_sys::Uint8Array::new(&buf).to_vec());
            }
        });
        let on_close = Closure::<dyn FnMut()>::new(move || closed());
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        Some(Socket {
            ws,
            on_open,
            on_message,
            on_close,
        })
    }

    fn send(&self, f: &Frame) {
        let _ = self.ws.send_with_u8_array(f.as_bytes());
    }

    fn close(&self) {
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

#[derive(Debug)]
pub struct Collab {
    pub room: String,
    replica: Option<Replica>,
    link: Link,
}

#[derive(Debug)]
enum Link {
    Browser(Hosting),
    Server(Server),
}

#[derive(Debug)]
enum Hosting {
    /// Waiting on IndexedDB. There is no replica yet.
    Loading,
    /// Nothing is hosted, so nothing can overwrite what is stored.
    Failed(&'static str),
    Open(Box<Hosted>),
}

#[derive(Debug)]
struct Hosted {
    room: LocalRoom,
    store: Store,
    /// When the room last changed, if no write has started since. Page
    /// clock, in ms.
    changed_at: Option<f64>,
    /// Writes started and not yet durable.
    writing: u32,
    /// The last write failed. A retry is pending.
    failed: bool,
}

#[derive(Debug, Default)]
struct Server {
    socket: Option<Socket>,
    /// The current socket has delivered its Welcome.
    welcomed: bool,
    /// Consecutive failed attempts, for backoff.
    attempts: u32,
    /// The server speaks a newer protocol. Reconnecting cannot help; only
    /// a reload that fetches the new app can.
    outdated: bool,
}

/// A browser document is written this long after its last change.
const SAVE_AFTER_MS: f64 = 300.0;

impl Collab {
    pub fn new(room: String, home: Home) -> Collab {
        let link = match home {
            Home::Browser => Link::Browser(Hosting::Loading),
            Home::Server => Link::Server(Server::default()),
        };
        Collab {
            room,
            replica: None,
            link,
        }
    }

    pub fn home(&self) -> Home {
        match self.link {
            Link::Browser(_) => Home::Browser,
            Link::Server(_) => Home::Server,
        }
    }

    pub fn replica(&self) -> Option<&Replica> {
        self.replica.as_ref()
    }

    pub fn replica_mut(&mut self) -> Option<&mut Replica> {
        self.replica.as_mut()
    }

    /// Connected to the server. A browser document never is.
    pub fn online(&self) -> bool {
        matches!(&self.link, Link::Server(s) if s.welcomed)
    }

    pub fn status(&self) -> String {
        let text = match (&self.link, &self.replica) {
            (Link::Browser(Hosting::Loading), _) => "opening",
            (Link::Browser(Hosting::Failed(why)), _) => why,
            (Link::Browser(Hosting::Open(h)), _) if h.failed => "could not save, retrying",
            (Link::Browser(Hosting::Open(h)), _) if h.changed_at.is_some() || h.writing > 0 => {
                "saving\u{2026}"
            }
            (Link::Browser(Hosting::Open(_)), _) => "saved in this browser",
            (Link::Server(s), _) if s.outdated => "a newer version is out: reload the page",
            (Link::Server(s), _) if s.welcomed => "online",
            (Link::Server(_), None) => "connecting",
            (Link::Server(_), Some(_)) => "offline, reconnecting",
        };
        text.into()
    }

    /// Hosts a browser document from what IndexedDB held. True when the
    /// replica was built: treat it like a first Welcome.
    pub fn host(&mut self, loaded: Result<(Store, Option<Vec<u8>>), &'static str>) -> bool {
        let Link::Browser(hosting) = &mut self.link else {
            return false;
        };
        let opened = loaded.and_then(|(store, bytes)| {
            let room =
                LocalRoom::restore(bytes.as_deref()).map_err(|_| "could not read this document")?;
            Ok((room, store))
        });
        match opened {
            Err(why) => {
                *hosting = Hosting::Failed(why);
                false
            }
            Ok((mut room, store)) => {
                self.replica = Some(room.join());
                // Joining granted a client id that must not be reissued.
                *hosting = Hosting::Open(Box::new(Hosted {
                    room,
                    store,
                    changed_at: Some(now()),
                    writing: 0,
                    failed: false,
                }));
                true
            }
        }
    }

    /// Starts writing a browser document's snapshot if it changed and has
    /// been still for `SAVE_AFTER_MS` at `at`, or at once when `at` is None.
    /// The future resolves when the write is durable; pass its outcome to
    /// `saved`.
    pub fn save(&mut self, at: Option<f64>) -> Option<JsFuture> {
        let Link::Browser(Hosting::Open(h)) = &mut self.link else {
            return None;
        };
        let changed = h.changed_at?;
        if at.is_some_and(|t| t - changed < SAVE_AFTER_MS) {
            return None;
        }
        h.changed_at = None;
        match h.store.put(&self.room, &h.room.snapshot()) {
            Ok(write) => {
                h.writing += 1;
                Some(write)
            }
            Err(e) => {
                leptos::logging::warn!("save failed: {e:?}");
                h.failed = true;
                h.changed_at = Some(now());
                None
            }
        }
    }

    pub fn saved(&mut self, ok: bool) {
        if let Link::Browser(Hosting::Open(h)) = &mut self.link {
            h.writing -= 1;
            h.failed = !ok;
            if !ok {
                h.changed_at.get_or_insert_with(now);
            }
        }
    }

    pub fn attach(&mut self, socket: Socket) {
        let Link::Server(s) = &mut self.link else {
            return;
        };
        if let Some(old) = s.socket.take() {
            old.close();
        }
        s.socket = Some(socket);
        s.welcomed = false;
    }

    pub fn opened(&self) {
        let Link::Server(s) = &self.link else {
            return;
        };
        let hello = match &self.replica {
            None => Replica::hello(),
            Some(r) => r.hello_again(),
        };
        if let Some(socket) = &s.socket {
            socket.send(&hello);
        }
    }

    /// One frame from the server.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Got, WireError> {
        let Link::Server(s) = &mut self.link else {
            return Err(WireError::Unexpected);
        };
        let got = receive(s, &mut self.replica, bytes);
        if let Err(WireError::Version { .. }) = got {
            s.outdated = true;
        }
        got
    }

    pub fn outdated(&self) -> bool {
        matches!(&self.link, Link::Server(s) if s.outdated)
    }

    /// Applies locally and settles it over the link. A browser document's
    /// room acks before this returns. A server document's edit is sent if
    /// online; offline edits are resent by `rejoin`. None before the replica
    /// exists.
    pub fn edit(&mut self, changes: Vec<Change>) -> Option<Result<Edit, Reject>> {
        let r = self.replica.as_mut()?;
        match &mut self.link {
            Link::Browser(Hosting::Open(h)) => {
                let result = h.room.edit(r, changes);
                if result.is_ok() {
                    h.changed_at = Some(now());
                }
                Some(result)
            }
            Link::Browser(_) => None,
            Link::Server(s) => {
                let result = r.edit(changes);
                if let Ok(e) = &result {
                    s.send(&e.send);
                }
                Some(result)
            }
        }
    }

    /// Shown to the server's other clients. A browser document has none.
    pub fn presence(&self, p: &Presence) {
        if let (Link::Server(s), Some(r)) = (&self.link, &self.replica) {
            s.send(&r.presence(p));
        }
    }

    /// The socket is gone. Returns how long to wait before the next try.
    pub fn closed(&mut self) -> u32 {
        let Link::Server(s) = &mut self.link else {
            return 0;
        };
        if let Some(old) = s.socket.take() {
            old.close();
        }
        s.welcomed = false;
        s.attempts = s.attempts.saturating_add(1);
        (250u32 << s.attempts.min(5)).min(5000)
    }
}

fn receive(s: &mut Server, replica: &mut Option<Replica>, bytes: &[u8]) -> Result<Got, WireError> {
    if !s.welcomed {
        let resend = match replica {
            None => {
                *replica = Some(Replica::join(bytes)?);
                Vec::new()
            }
            Some(r) => r.rejoin(bytes)?,
        };
        s.welcomed = true;
        s.attempts = 0;
        for f in &resend {
            s.send(f);
        }
        return Ok(Got::Welcome);
    }
    let r = replica.as_mut().ok_or(WireError::Unexpected)?;
    r.receive(bytes).map(Got::Update)
}

impl Server {
    fn send(&self, f: &Frame) {
        if let (true, Some(socket)) = (self.welcomed, &self.socket) {
            socket.send(f);
        }
    }
}

/// The page clock, in ms.
pub fn now() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now())
}
