//! The sync shell: the replica that outlives every connection, and the link
//! that settles its edits.
//!
//! A document this browser holds is hosted by a `LocalRoom` in this tab,
//! restored from and saved to IndexedDB, until its holder shares it. Sharing
//! seeds the server's room with the replica's document and moves the link to
//! the server; the copy keeps being saved from the replica. Stopping hosts it
//! in the tab again. A guest, who opened a link and holds no copy, joins the
//! session with a hello and keeps nothing; once the session has ended there
//! is nothing to show.
//!
//! A server link is one WebSocket per attempt carrying binary `doc` frames.
//! The first frame the server sends is a Welcome, or Ended when no session
//! is live. The first ever Welcome builds the replica (`join`); later ones
//! adopt the server state and resend what is still queued (`rejoin`).
//! Nothing is sent before it.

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

/// What one server frame did.
#[derive(Debug)]
pub enum Got {
    /// The replica was built or rebuilt from a Welcome. Rebuild everything.
    Welcome,
    Update(Update),
    /// No session was live. The next socket seeds one; nothing changed yet.
    Reseed,
    /// No session was live and this tab cannot start one. The replica is
    /// gone.
    Ended,
}

/// What opening IndexedDB led to.
#[derive(Debug)]
pub enum Hosted {
    /// The replica was built. Treat it like a first Welcome.
    Welcome,
    /// The document lives in a server session. Open a socket.
    Connect,
    /// Nothing to show.
    Failed,
}

/// Whether the holder of this document can share it now, or stop.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Share {
    Start,
    Stop,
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

/// Where edits settle. Only `Local` and `Sharing` hold a copy, and only they
/// write IndexedDB.
#[derive(Debug)]
enum Link {
    /// Waiting on IndexedDB. There is no replica yet.
    Loading(Then),
    /// Nothing is hosted, so nothing can overwrite what is stored.
    Failed(&'static str),
    /// This browser's copy, hosted in the tab. No socket.
    Local(Box<Local>),
    /// This browser's copy, shared through the server's room.
    Sharing(Box<Sharing>),
    /// Opened from a link with no copy. Keeps nothing.
    Guest(Server),
    /// A guest found no session. There is no replica.
    Ended,
}

/// What `Loading` becomes.
#[derive(Copy, Clone, Debug)]
enum Then {
    /// Host the stored copy in the tab.
    Host,
    /// A document listed before documents lived in browsers: join its
    /// server session and start keeping a copy.
    Migrate,
}

#[derive(Debug)]
struct Local {
    room: LocalRoom,
    copy: Kept,
}

#[derive(Debug)]
struct Sharing {
    server: Server,
    copy: Kept,
    first: First,
}

/// What a sharing tab sends first on its next socket.
#[derive(Copy, Clone, Debug)]
enum First {
    /// Start the session from the replica's document, or join it if live.
    Seed,
    /// Rejoin the session this tab was welcomed into.
    Hello,
}

/// The IndexedDB copy and its save state.
#[derive(Debug)]
struct Kept {
    store: Store,
    /// When the document last changed, if no write has started since. Page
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

/// A copy is written this long after its last change.
const SAVE_AFTER_MS: f64 = 300.0;

impl Collab {
    pub fn new(room: String, home: Home) -> Collab {
        let link = match home {
            Home::Browser => Link::Loading(Then::Host),
            Home::Server => Link::Loading(Then::Migrate),
            Home::Guest => Link::Guest(Server::default()),
        };
        Collab {
            room,
            replica: None,
            link,
        }
    }

    /// Waiting on IndexedDB: call `host` with what it held.
    pub fn loading(&self) -> bool {
        matches!(self.link, Link::Loading(_))
    }

    pub fn replica(&self) -> Option<&Replica> {
        self.replica.as_ref()
    }

    pub fn replica_mut(&mut self) -> Option<&mut Replica> {
        self.replica.as_mut()
    }

    fn server(&self) -> Option<&Server> {
        match &self.link {
            Link::Sharing(s) => Some(&s.server),
            Link::Guest(s) => Some(s),
            _ => None,
        }
    }

    fn server_mut(&mut self) -> Option<&mut Server> {
        match &mut self.link {
            Link::Sharing(s) => Some(&mut s.server),
            Link::Guest(s) => Some(s),
            _ => None,
        }
    }

    fn copy_mut(&mut self) -> Option<&mut Kept> {
        match &mut self.link {
            Link::Local(l) => Some(&mut l.copy),
            Link::Sharing(s) => Some(&mut s.copy),
            _ => None,
        }
    }

    /// In a server session and welcomed into it.
    pub fn online(&self) -> bool {
        self.server().is_some_and(|s| s.welcomed)
    }

    /// The share control to show, if any.
    pub fn share(&self) -> Option<Share> {
        match &self.link {
            Link::Local(_) => Some(Share::Start),
            Link::Sharing(_) if self.replica.is_some() => Some(Share::Stop),
            _ => None,
        }
    }

    pub fn status(&self) -> String {
        let saving = |c: &Kept| {
            if c.failed {
                Some("could not save, retrying")
            } else if c.changed_at.is_some() || c.writing > 0 {
                Some("saving\u{2026}")
            } else {
                None
            }
        };
        let text = match &self.link {
            Link::Loading(_) => "opening",
            Link::Failed(why) => why,
            Link::Local(l) => saving(&l.copy).unwrap_or("saved in this browser"),
            Link::Ended => "This session has ended",
            Link::Sharing(s) if s.server.outdated => "a newer version is out: reload the page",
            Link::Guest(s) if s.outdated => "a newer version is out: reload the page",
            Link::Sharing(s) if s.server.welcomed => {
                return match saving(&s.copy) {
                    Some(why) => format!("shared \u{b7} online \u{b7} {why}"),
                    None => "shared \u{b7} online".into(),
                };
            }
            Link::Sharing(_) if self.replica.is_none() => "connecting",
            Link::Sharing(_) => "shared \u{b7} connecting",
            Link::Guest(s) if s.welcomed => "online",
            Link::Guest(_) if self.replica.is_none() => "connecting",
            Link::Guest(_) => "offline, reconnecting",
        };
        text.into()
    }

    /// Takes what IndexedDB held for this document.
    pub fn host(&mut self, loaded: Result<(Store, Option<Vec<u8>>), &'static str>) -> Hosted {
        let Link::Loading(then) = self.link else {
            return Hosted::Failed;
        };
        match (then, loaded) {
            (Then::Host, Err(why)) => {
                self.link = Link::Failed(why);
                Hosted::Failed
            }
            (Then::Host, Ok((store, bytes))) => {
                let Ok(mut room) = LocalRoom::restore(bytes.as_deref()) else {
                    self.link = Link::Failed("could not read this document");
                    return Hosted::Failed;
                };
                self.replica = Some(room.join());
                // Joining granted a client id that must not be reissued.
                self.link = Link::Local(Box::new(Local {
                    room,
                    copy: Kept::new(store, Some(now())),
                }));
                Hosted::Welcome
            }
            (Then::Migrate, Ok((store, _))) => {
                self.link = Link::Sharing(Box::new(Sharing {
                    server: Server::default(),
                    copy: Kept::new(store, None),
                    first: First::Hello,
                }));
                Hosted::Connect
            }
            (Then::Migrate, Err(why)) => {
                leptos::logging::warn!("cannot keep a copy, joining as a guest: {why}");
                self.link = Link::Guest(Server::default());
                Hosted::Connect
            }
        }
    }

    /// Moves a hosted document to a server session that its first socket
    /// seeds. True when the caller should connect.
    pub fn start_sharing(&mut self) -> bool {
        let Link::Local(local) = std::mem::replace(&mut self.link, Link::Ended) else {
            return false;
        };
        let Local { copy, .. } = *local;
        self.link = Link::Sharing(Box::new(Sharing {
            server: Server::default(),
            copy,
            first: First::Seed,
        }));
        true
    }

    /// Leaves the server session and hosts the document in the tab again,
    /// as the replica holds it. True when the replica was rebuilt.
    pub fn stop_sharing(&mut self) -> bool {
        let (Link::Sharing(_), Some(replica)) = (&self.link, self.replica.as_mut()) else {
            return false;
        };
        let Link::Sharing(sharing) = std::mem::replace(&mut self.link, Link::Ended) else {
            unreachable!("matched above");
        };
        let Sharing {
            server, mut copy, ..
        } = *sharing;
        if let Some(socket) = server.socket {
            socket.close();
        }
        let room = LocalRoom::adopt(replica);
        copy.changed_at.get_or_insert_with(now);
        self.link = Link::Local(Box::new(Local { room, copy }));
        true
    }

    /// Starts writing the copy if it changed and has been still for
    /// `SAVE_AFTER_MS` at `at`, or at once when `at` is None. The future
    /// resolves when the write is durable; pass its outcome to `saved`.
    pub fn save(&mut self, at: Option<f64>) -> Option<JsFuture> {
        let changed = self.copy_mut()?.changed_at?;
        if at.is_some_and(|t| t - changed < SAVE_AFTER_MS) {
            return None;
        }
        let bytes = match (&self.link, &self.replica) {
            (Link::Local(l), _) => l.room.snapshot(),
            (Link::Sharing(_), Some(r)) => doc::seed(r.doc()),
            _ => return None,
        };
        let room = self.room.clone();
        let copy = self.copy_mut()?;
        copy.changed_at = None;
        match copy.store.put(&room, &bytes) {
            Ok(write) => {
                copy.writing += 1;
                Some(write)
            }
            Err(e) => {
                leptos::logging::warn!("save failed: {e:?}");
                copy.failed = true;
                copy.changed_at = Some(now());
                None
            }
        }
    }

    pub fn saved(&mut self, ok: bool) {
        if let Some(copy) = self.copy_mut() {
            copy.writing = copy.writing.saturating_sub(1);
            copy.failed = !ok;
            if !ok {
                copy.changed_at.get_or_insert_with(now);
            }
        }
    }

    /// True while the link wants a socket.
    pub fn connects(&self) -> bool {
        self.server().is_some_and(|s| !s.outdated)
    }

    pub fn attach(&mut self, socket: Socket) {
        let Some(s) = self.server_mut() else {
            socket.close();
            return;
        };
        if let Some(old) = s.socket.take() {
            old.close();
        }
        s.socket = Some(socket);
        s.welcomed = false;
    }

    pub fn opened(&self) {
        let r = self.replica.as_ref();
        let first = match &self.link {
            Link::Sharing(s) => match (s.first, r) {
                (First::Seed, Some(r)) => r.seed(),
                (_, Some(r)) => r.hello_again(),
                (_, None) => Replica::hello(),
            },
            Link::Guest(_) => r.map_or_else(Replica::hello, Replica::hello_again),
            _ => return,
        };
        if let Some(socket) = self.server().and_then(|s| s.socket.as_ref()) {
            socket.send(&first);
        }
    }

    /// One frame from the server.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Got, WireError> {
        let welcomed = self.server().is_some_and(|s| s.welcomed);
        if !welcomed && Replica::ended(bytes) {
            return Ok(self.ended());
        }
        let got = match &mut self.link {
            Link::Sharing(s) => receive(&mut s.server, &mut self.replica, bytes),
            Link::Guest(s) => receive(s, &mut self.replica, bytes),
            _ => return Err(WireError::Unexpected),
        };
        if let Err(WireError::Version { .. }) = got
            && let Some(s) = self.server_mut()
        {
            s.outdated = true;
        }
        if let (Link::Sharing(s), Ok(g)) = (&mut self.link, &got) {
            if let Got::Welcome = g {
                s.first = First::Hello;
            }
            if !matches!(g, Got::Update(u) if u.peers_changed) {
                s.copy.changed_at.get_or_insert_with(now);
            }
        }
        got
    }

    /// The server had no session. A sharing tab with a replica seeds one on
    /// its next socket; anyone else has nothing left to show.
    fn ended(&mut self) -> Got {
        match (&mut self.link, &self.replica) {
            (Link::Sharing(s), Some(_)) => {
                s.first = First::Seed;
                Got::Reseed
            }
            _ => {
                if let Some(socket) = self.server_mut().and_then(|s| s.socket.take()) {
                    socket.close();
                }
                self.link = Link::Ended;
                self.replica = None;
                Got::Ended
            }
        }
    }

    /// Applies locally and settles it over the link. A hosted document's
    /// room acks before this returns. In a session the edit is sent if
    /// online; offline edits are resent by `rejoin`. None without a replica.
    pub fn edit(&mut self, changes: Vec<Change>) -> Option<Result<Edit, Reject>> {
        let r = self.replica.as_mut()?;
        let result = match &mut self.link {
            Link::Local(l) => l.room.edit(r, changes),
            Link::Sharing(s) => send_edit(&s.server, r, changes),
            Link::Guest(s) => send_edit(s, r, changes),
            Link::Loading(_) | Link::Failed(_) | Link::Ended => return None,
        };
        if result.is_ok()
            && let Some(copy) = self.copy_mut()
        {
            copy.changed_at = Some(now());
        }
        Some(result)
    }

    /// Shown to the session's other clients. A hosted document has none.
    pub fn presence(&self, p: &Presence) {
        if let (Some(s), Some(r)) = (self.server(), &self.replica) {
            s.send(&r.presence(p));
        }
    }

    /// The socket is gone. Returns how long to wait before the next try, or
    /// None when the link wants no socket.
    pub fn closed(&mut self) -> Option<u32> {
        let s = self.server_mut()?;
        if let Some(old) = s.socket.take() {
            old.close();
        }
        s.welcomed = false;
        if s.outdated {
            return None;
        }
        s.attempts = s.attempts.saturating_add(1);
        Some((250u32 << s.attempts.min(5)).min(5000))
    }
}

impl Kept {
    fn new(store: Store, changed_at: Option<f64>) -> Kept {
        Kept {
            store,
            changed_at,
            writing: 0,
            failed: false,
        }
    }
}

fn send_edit(s: &Server, r: &mut Replica, changes: Vec<Change>) -> Result<Edit, Reject> {
    let result = r.edit(changes);
    if let Ok(e) = &result {
        s.send(&e.send);
    }
    result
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
