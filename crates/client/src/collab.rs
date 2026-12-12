//! The sync shell: the replica that outlives every connection, and the link
//! that settles its edits.
//!
//! A document this browser holds is hosted by a `LocalRoom` in this tab,
//! restored from and saved to IndexedDB. Alone, the tab needs no server.
//! Inviting opens a doorbell: an idle socket that sent `Listen` and carries
//! no document. When someone opens the link the server rings it, the tab
//! seeds the room from its replica, and the link moves to the server; the
//! copy keeps being saved from the replica. When the room is down to this
//! tab the server says `Alone` and the tab hosts the document again,
//! listening on the same socket.
//!
//! A guest, who opened a link and holds no copy, joins with a hello and
//! keeps nothing while others are there. Left alone it takes the document
//! as its own copy and is a holder that has not invited anyone. A guest that finds nobody holding the document has
//! nothing to show.
//!
//! The first frame the server sends on a member's socket is a Welcome. The
//! first ever Welcome builds the replica (`join`); later ones adopt the
//! server state and resend what is still queued (`rejoin`).

use std::rc::Rc;

use client::documents::{Home, Remembered};
use client::local::LocalRoom;
use doc::{Authority, Change, Doc, Edit, Frame, Presence, Reject, Replica, Update, WireError};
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
    /// `aside` is this copy as it was before, when it had been edited
    /// alone and the room's document differs: keep it as a new document.
    Welcome {
        aside: Option<Vec<u8>>,
    },
    Update(Update),
    /// The room is gone and this tab hosts the copy again. Rebuild.
    Alone,
    /// A guest left alone keeps the document: open storage and `host`.
    TakeOver,
    /// Nobody holds the document. The replica is gone.
    Ended,
    /// Only the link changed.
    Quiet,
}

/// The invite control a holder sees.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Invite {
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

/// Where edits settle. Only `Local` and a holder's `Live` hold a copy, and
/// only they write IndexedDB.
#[derive(Debug)]
enum Link {
    /// Waiting on IndexedDB.
    Loading(Then),
    /// Nothing is hosted, so nothing can overwrite what is stored.
    Failed(&'static str),
    /// This browser's copy, hosted in the tab.
    Local(Box<Local>),
    /// In the server's room with someone else. `copy` is None for a guest.
    Live(Box<Live>),
    /// A guest found nobody holding the document. There is no replica.
    Ended,
}

/// What `Loading` becomes.
#[derive(Debug)]
enum Then {
    /// Host the stored copy in the tab, resuming what it was doing.
    Host(Remembered),
    /// A document listed before documents lived in browsers: join its
    /// server session and start keeping a copy.
    Migrate,
    /// A guest left alone: keep this room's document as the copy.
    Keep(Box<LocalRoom>),
}

#[derive(Debug)]
struct Local {
    room: LocalRoom,
    copy: Kept,
    /// Some while inviting: a socket that sent `Listen`.
    doorbell: Option<Server>,
}

#[derive(Debug)]
struct Live {
    server: Server,
    copy: Option<Kept>,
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
    /// Edited in the tab since this copy was last in a room.
    edited_alone: bool,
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
    pub fn new(room: String, home: Home, remembered: Remembered) -> Collab {
        let link = match home {
            Home::Browser => Link::Loading(Then::Host(remembered)),
            Home::Server => Link::Loading(Then::Migrate),
            Home::Guest => Link::Live(Box::new(Live {
                server: Server::default(),
                copy: None,
            })),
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
            Link::Local(l) => l.doorbell.as_ref(),
            Link::Live(l) => Some(&l.server),
            _ => None,
        }
    }

    fn server_mut(&mut self) -> Option<&mut Server> {
        match &mut self.link {
            Link::Local(l) => l.doorbell.as_mut(),
            Link::Live(l) => Some(&mut l.server),
            _ => None,
        }
    }

    fn copy(&self) -> Option<&Kept> {
        match &self.link {
            Link::Local(l) => Some(&l.copy),
            Link::Live(l) => l.copy.as_ref(),
            _ => None,
        }
    }

    fn copy_mut(&mut self) -> Option<&mut Kept> {
        match &mut self.link {
            Link::Local(l) => Some(&mut l.copy),
            Link::Live(l) => l.copy.as_mut(),
            _ => None,
        }
    }

    /// In a room and welcomed into it.
    pub fn online(&self) -> bool {
        matches!(&self.link, Link::Live(l) if l.server.welcomed)
    }

    /// The invite control to show. Only holders see one.
    pub fn invite(&self) -> Option<Invite> {
        match &self.link {
            Link::Local(l) if l.doorbell.is_none() => Some(Invite::Start),
            Link::Local(_) => Some(Invite::Stop),
            Link::Live(l) if l.copy.is_some() && self.replica.is_some() => Some(Invite::Stop),
            _ => None,
        }
    }

    /// What a holder's copy is doing, to resume when it is opened again.
    /// None for anyone without a copy.
    pub fn remembered(&self) -> Option<Remembered> {
        let edited_alone = self.copy()?.edited_alone;
        let inviting = match &self.link {
            Link::Local(l) => l.doorbell.is_some(),
            _ => true,
        };
        Some(Remembered {
            inviting,
            edited_alone,
        })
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
        let with = |text: String, c: Option<&Kept>| match c.and_then(saving) {
            Some(why) => format!("{text} \u{b7} {why}"),
            None => text,
        };
        match &self.link {
            Link::Loading(_) => "opening".into(),
            Link::Failed(why) => (*why).into(),
            Link::Ended => "The host is offline".into(),
            Link::Local(l) if l.doorbell.is_some() => {
                with("inviting \u{b7} waiting for someone".into(), Some(&l.copy))
            }
            Link::Local(l) => with("only you".into(), Some(&l.copy)),
            Link::Live(l) if l.server.outdated => "a newer version is out: reload the page".into(),
            Link::Live(l) if l.server.welcomed => {
                let n = self.replica.as_ref().map_or(0, |r| r.peers().len()) + 1;
                let people = if n == 1 { "person" } else { "people" };
                with(format!("live \u{b7} {n} {people}"), l.copy.as_ref())
            }
            Link::Live(_) if self.replica.is_none() => "connecting".into(),
            Link::Live(_) => "live \u{b7} reconnecting".into(),
        }
    }

    /// Takes what IndexedDB held for this document. True when the replica
    /// was built from it.
    pub fn host(&mut self, loaded: Result<(Store, Option<Vec<u8>>), &'static str>) -> bool {
        let then = match std::mem::replace(&mut self.link, Link::Ended) {
            Link::Loading(then) => then,
            other => {
                self.link = other;
                return false;
            }
        };
        match (then, loaded) {
            (Then::Host(_) | Then::Keep(_), Err(why)) => {
                self.link = Link::Failed(why);
                false
            }
            (Then::Host(r), Ok((store, bytes))) => {
                let Ok(mut room) = LocalRoom::restore(bytes.as_deref()) else {
                    self.link = Link::Failed("could not read this document");
                    return false;
                };
                self.replica = Some(room.join());
                // Joining granted a client id that must not be reissued.
                let mut copy = Kept::new(store, Some(now()));
                copy.edited_alone = r.edited_alone;
                self.link = Link::Local(Box::new(Local {
                    room,
                    copy,
                    doorbell: r.inviting.then(Server::default),
                }));
                true
            }
            (Then::Keep(room), Ok((store, _))) => {
                self.link = Link::Local(Box::new(Local {
                    room: *room,
                    copy: Kept::new(store, Some(now())),
                    doorbell: None,
                }));
                false
            }
            (Then::Migrate, Ok((store, _))) => {
                self.link = Link::Live(Box::new(Live {
                    server: Server::default(),
                    copy: Some(Kept::new(store, None)),
                }));
                false
            }
            (Then::Migrate, Err(why)) => {
                leptos::logging::warn!("cannot keep a copy, joining as a guest: {why}");
                self.link = Link::Live(Box::new(Live {
                    server: Server::default(),
                    copy: None,
                }));
                false
            }
        }
    }

    /// Opens the doorbell. True when the caller should connect.
    pub fn start_inviting(&mut self) -> bool {
        match &mut self.link {
            Link::Local(l) if l.doorbell.is_none() => {
                l.doorbell = Some(Server::default());
                true
            }
            _ => false,
        }
    }

    /// Closes the doorbell. In a room this tab leaves it and hosts the
    /// document again, as the replica holds it. True when the replica was
    /// rebuilt.
    pub fn stop_inviting(&mut self) -> bool {
        match &mut self.link {
            Link::Local(l) => {
                if let Some(socket) = l.doorbell.take().and_then(|s| s.socket) {
                    socket.close();
                }
                false
            }
            Link::Live(l) if l.copy.is_some() => {
                let Some(replica) = self.replica.as_mut() else {
                    return false;
                };
                let Link::Live(live) = std::mem::replace(&mut self.link, Link::Ended) else {
                    unreachable!("matched above");
                };
                let Live { server, copy } = *live;
                if let Some(socket) = server.socket {
                    socket.close();
                }
                let mut copy = copy.expect("matched above");
                copy.changed_at.get_or_insert_with(now);
                self.link = Link::Local(Box::new(Local {
                    room: LocalRoom::adopt(replica),
                    copy,
                    doorbell: None,
                }));
                true
            }
            _ => false,
        }
    }

    /// Starts writing the copy if it changed and has been still for
    /// `SAVE_AFTER_MS` at `at`, or at once when `at` is None. The future
    /// resolves when the write is durable; pass its outcome to `saved`.
    pub fn save(&mut self, at: Option<f64>) -> Option<JsFuture> {
        let changed = self.copy()?.changed_at?;
        if at.is_some_and(|t| t - changed < SAVE_AFTER_MS) {
            return None;
        }
        let bytes = match (&self.link, &self.replica) {
            (Link::Local(l), _) => l.room.snapshot(),
            (Link::Live(_), Some(r)) => doc::seed(r.doc()),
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

    /// Starts writing `bytes` as document `id` in this copy's store.
    pub fn keep_aside(&self, id: &str, bytes: &[u8]) -> Option<JsFuture> {
        match self.copy()?.store.put(id, bytes) {
            Ok(write) => Some(write),
            Err(e) => {
                leptos::logging::warn!("could not keep your version: {e:?}");
                None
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
        let first = match &self.link {
            Link::Local(_) => Replica::listen(),
            Link::Live(_) => self
                .replica
                .as_ref()
                .map_or_else(Replica::hello, Replica::hello_again),
            _ => return,
        };
        if let Some(socket) = self.server().and_then(|s| s.socket.as_ref()) {
            socket.send(&first);
        }
    }

    /// One frame from the server.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Got, WireError> {
        let live = match &mut self.link {
            Link::Local(l) if l.doorbell.is_some() => {
                return Ok(if Replica::rung(bytes) {
                    self.answer()
                } else {
                    Got::Quiet
                });
            }
            Link::Live(l) => l,
            _ => return Err(WireError::Unexpected),
        };
        if Replica::alone(bytes) || (!live.server.welcomed && Replica::ended(bytes)) {
            return Ok(self.alone());
        }
        if Replica::rung(bytes) {
            return Ok(Got::Quiet);
        }
        let before = match (&live.copy, &self.replica) {
            (Some(c), Some(r)) if c.edited_alone && !live.server.welcomed => {
                Some(doc::seed(r.doc()))
            }
            _ => None,
        };
        let got = receive(&mut live.server, &mut self.replica, bytes);
        if let Err(WireError::Version { .. }) = got {
            live.server.outdated = true;
        }
        let got = got?;
        let Some(copy) = live.copy.as_mut() else {
            return Ok(got);
        };
        if !matches!(&got, Got::Update(u) if u.peers_changed) {
            copy.changed_at.get_or_insert_with(now);
        }
        let Got::Welcome { .. } = got else {
            return Ok(got);
        };
        copy.edited_alone = false;
        let now_doc = self.replica.as_ref().map(Replica::doc);
        let aside = before.filter(|b| now_doc.is_some_and(|d| !same(b, d)));
        Ok(Got::Welcome { aside })
    }

    /// The doorbell rang: seed the room from the replica on the same
    /// socket and wait for its Welcome.
    fn answer(&mut self) -> Got {
        let Some(seed) = self.replica.as_ref().map(Replica::seed) else {
            return Got::Quiet;
        };
        let Link::Local(local) = std::mem::replace(&mut self.link, Link::Ended) else {
            unreachable!("only a doorbell rings");
        };
        let Local { copy, doorbell, .. } = *local;
        let server = doorbell.expect("only a doorbell rings");
        if let Some(socket) = &server.socket {
            socket.send(&seed);
        }
        self.link = Link::Live(Box::new(Live {
            server,
            copy: Some(copy),
        }));
        Got::Quiet
    }

    /// The room is gone, or a hello found none. A holder hosts its copy in
    /// the tab and listens again; a guest with a replica takes it as its
    /// own copy; anyone else has nothing left to show.
    fn alone(&mut self) -> Got {
        let Link::Live(live) = std::mem::replace(&mut self.link, Link::Ended) else {
            unreachable!("called on a live link");
        };
        let Live { mut server, copy } = *live;
        let Some(replica) = self.replica.as_mut() else {
            if let Some(socket) = server.socket {
                socket.close();
            }
            return Got::Ended;
        };
        let room = LocalRoom::adopt(replica);
        match copy {
            Some(mut copy) => {
                copy.changed_at.get_or_insert_with(now);
                server.welcomed = false;
                // After Ended the server closes this socket and the next
                // one listens; after Alone this one already does.
                if let Some(socket) = &server.socket {
                    socket.send(&Replica::listen());
                }
                self.link = Link::Local(Box::new(Local {
                    room,
                    copy,
                    doorbell: Some(server),
                }));
                Got::Alone
            }
            None => {
                if let Some(socket) = server.socket {
                    socket.close();
                }
                self.link = Link::Loading(Then::Keep(Box::new(room)));
                Got::TakeOver
            }
        }
    }

    /// Applies locally and settles it over the link. A hosted document's
    /// room acks before this returns. In a room the edit is sent if online;
    /// offline edits are resent by `rejoin`. None without a replica.
    pub fn edit(&mut self, changes: Vec<Change>) -> Option<Result<Edit, Reject>> {
        let r = self.replica.as_mut()?;
        let result = match &mut self.link {
            Link::Local(l) => {
                let result = l.room.edit(r, changes);
                l.copy.edited_alone |= result.is_ok();
                result
            }
            Link::Live(l) => send_edit(&l.server, r, changes),
            Link::Loading(_) | Link::Failed(_) | Link::Ended => return None,
        };
        if result.is_ok()
            && let Some(copy) = self.copy_mut()
        {
            copy.changed_at = Some(now());
        }
        Some(result)
    }

    /// Shown to the room's other members. A hosted document has none.
    pub fn presence(&self, p: &Presence) {
        if let (Link::Live(l), Some(r)) = (&self.link, &self.replica) {
            l.server.send(&r.presence(p));
        }
    }

    /// Closes the socket and does not reopen it.
    pub fn hang_up(&mut self) {
        if let Some(s) = self.server_mut() {
            if let Some(socket) = s.socket.take() {
                socket.close();
            }
            s.welcomed = false;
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

/// True if `seed` holds the same document as `doc`, once both are
/// restored the way a room restores a seed.
fn same(seed: &[u8], doc: &Doc) -> bool {
    let restored = |bytes: &[u8]| {
        Authority::restore(Some(bytes), std::iter::empty()).map(|a| a.doc().encode())
    };
    restored(seed).ok() == restored(&doc::seed(doc)).ok()
}

impl Kept {
    fn new(store: Store, changed_at: Option<f64>) -> Kept {
        Kept {
            store,
            changed_at,
            writing: 0,
            failed: false,
            edited_alone: false,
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
        return Ok(Got::Welcome { aside: None });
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
