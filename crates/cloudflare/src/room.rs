//! One lightdraw room: the Cloudflare port of `crates/server`'s room task.
//!
//! The object holds a document only while two or more people are in it.
//! Every socket is accepted with the hibernation API, so a holder's idle
//! doorbell costs nothing: with only doorbells open the object may leave
//! memory, and the next message wakes it. What a socket is (new, listening,
//! a parked `Hello`, or a member) lives in its attachment, which survives
//! hibernation; the `Authority` lives in memory only while the room is
//! live, and a pending timer keeps the object in memory meanwhile.
//!
//! When a `Hello` arrives, or a second holder listens, the oldest listener
//! is sent `Ring` and answers with a `Seed` that starts the room; every
//! other listener is then rung and joins. When the room is down to one
//! member for `GRACE`, that member is sent `Alone` and listens again. If the
//! runtime evicts the object anyway, it wakes with members but no
//! `Authority` and sends each of them `Alone`; the next ring restarts the
//! room from a holder's copy. Nothing is written to storage. A room that
//! older versions saved in the object's SQLite is read, as if seeded, when
//! a `Hello` finds nobody listening.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use doc::{Authority, ClientId, Frame, Opening, Start, Step, To, WireError};
use serde::{Deserialize, Serialize};
use worker::{
    Delay, DurableObject, Env, Request, Response, Result, SqlStorage, SqlStorageValue, State,
    WebSocket, WebSocketIncomingMessage, WebSocketPair, console_error, durable_object,
    wasm_bindgen_futures,
};

/// How long a room down to one member lasts, so a reload does not end it.
const GRACE: Duration = Duration::from_secs(5);
/// How long a ring waits for its `Seed`.
const RING: Duration = Duration::from_secs(10);

pub fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A socket's attachment. Orders listeners and survives hibernation.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Tag {
    conn: u64,
    role: Role,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Role {
    /// Accepted; its first frame has not arrived.
    New,
    /// A holder's idle socket. It carries no document.
    Listen,
    /// A `Hello` waiting for a listener's `Seed`.
    Parked { hello: Vec<u8> },
    Member,
}

#[durable_object]
pub struct Room {
    shared: Rc<Shared>,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Room").finish_non_exhaustive()
    }
}

struct Shared {
    state: Rc<State>,
    sql: SqlStorage,
    phase: RefCell<Phase>,
    next_conn: Cell<u64>,
    /// The deadline the alarm was last pointed at. Forgotten with the
    /// object's memory: an alarm left from before finds nothing due.
    alarm: Cell<Option<f64>>,
}

enum Phase {
    /// No document, and nobody waits for one.
    Idle,
    /// `rung`, the oldest listener, was asked for the document at `since`
    /// (ms since the epoch).
    Ringing { rung: u64, since: f64 },
    Live(Box<Live>),
}

struct Live {
    auth: Authority,
    members: HashMap<ClientId, WebSocket>,
    conns: HashMap<u64, ClientId>,
    /// Since when one member is left, in ms since the epoch.
    thinned: Option<f64>,
}

impl DurableObject for Room {
    fn new(state: State, _env: Env) -> Self {
        let sql = state.storage().sql();
        let next_conn = state
            .get_websockets()
            .iter()
            .filter_map(tag)
            .map(|t| t.conn + 1)
            .max()
            .unwrap_or(1);
        Room {
            shared: Rc::new(Shared {
                state: Rc::new(state),
                sql,
                phase: RefCell::new(Phase::Idle),
                next_conn: Cell::new(next_conn),
                alarm: Cell::new(None),
            }),
        }
    }

    async fn fetch(&self, _req: Request) -> Result<Response> {
        let pair = WebSocketPair::new()?;
        self.shared.state.accept_web_socket(&pair.server);
        let conn = self.shared.next_conn.get();
        self.shared.next_conn.set(conn + 1);
        set_tag(&pair.server, conn, Role::New);
        Response::from_websocket(pair.client)
    }

    async fn websocket_message(&self, ws: WebSocket, msg: WebSocketIncomingMessage) -> Result<()> {
        self.shared.recover();
        match msg {
            WebSocketIncomingMessage::Binary(bytes) => self.shared.message(&ws, &bytes),
            WebSocketIncomingMessage::String(_) => self.shared.drop_socket(&ws),
        }
        self.shared.settle().await
    }

    async fn websocket_close(
        &self,
        ws: WebSocket,
        _code: usize,
        _reason: String,
        _was_clean: bool,
    ) -> Result<()> {
        self.shared.recover();
        self.shared.leave(&ws);
        self.shared.settle().await
    }

    async fn websocket_error(&self, ws: WebSocket, _error: worker::Error) -> Result<()> {
        self.shared.recover();
        self.shared.leave(&ws);
        self.shared.settle().await
    }

    async fn alarm(&self) -> Result<Response> {
        // It has gone off, so it is no longer set.
        self.shared.alarm.set(None);
        self.shared.recover();
        self.shared.expire();
        self.shared.settle().await?;
        Response::empty()
    }
}

fn tag(ws: &WebSocket) -> Option<Tag> {
    ws.deserialize_attachment().ok().flatten()
}

fn set_tag(ws: &WebSocket, conn: u64, role: Role) {
    if let Err(why) = ws.serialize_attachment(Tag { conn, role }) {
        console_error!("could not tag socket {conn}: {why}");
    }
}

fn send(ws: &WebSocket, frame: &Frame) {
    let _ = ws.send_with_bytes(frame.as_bytes());
}

fn close(ws: &WebSocket) {
    let _ = ws.close(Some(1000), None::<&str>);
}

fn now() -> f64 {
    worker::js_sys::Date::now()
}

impl Shared {
    /// Every open socket with its tag.
    fn sockets(&self) -> Vec<(WebSocket, Tag)> {
        self.state
            .get_websockets()
            .into_iter()
            .filter_map(|ws| tag(&ws).map(|t| (ws, t)))
            .collect()
    }

    /// Listeners, oldest first.
    fn listeners(&self) -> Vec<(WebSocket, u64)> {
        let mut l: Vec<_> = self
            .sockets()
            .into_iter()
            .filter(|(_, t)| t.role == Role::Listen)
            .map(|(ws, t)| (ws, t.conn))
            .collect();
        l.sort_by_key(|(_, c)| *c);
        l
    }

    fn parked(&self) -> Vec<(WebSocket, u64, Vec<u8>)> {
        let mut p: Vec<_> = self
            .sockets()
            .into_iter()
            .filter_map(|(ws, t)| match t.role {
                Role::Parked { hello } => Some((ws, t.conn, hello)),
                _ => None,
            })
            .collect();
        p.sort_by_key(|(_, c, _)| *c);
        p
    }

    /// After the object left memory: members of a room whose document is
    /// gone are told they are alone, and parked hellos are rung for again.
    fn recover(&self) {
        if let Phase::Live(_) = *self.phase.borrow() {
            return;
        }
        for (ws, t) in self.sockets() {
            if t.role == Role::Member {
                send(&ws, &Authority::alone());
                set_tag(&ws, t.conn, Role::Listen);
            }
        }
        // Not held while ringing, which changes the phase.
        let idle = matches!(*self.phase.borrow(), Phase::Idle);
        if idle && !self.parked().is_empty() {
            self.ring();
        }
    }

    fn message(&self, ws: &WebSocket, bytes: &[u8]) {
        let Some(t) = tag(ws) else {
            close(ws);
            return;
        };
        match t.role {
            Role::Member => self.member_frame(ws, t.conn, bytes),
            Role::Parked { .. } => {}
            Role::New | Role::Listen => match Authority::opening(bytes) {
                Ok(Opening::Listen) if t.role == Role::New => self.listen(ws, t.conn),
                Ok(Opening::Hello) if t.role == Role::New => self.hello(ws, t.conn, bytes),
                Ok(Opening::Seed) => self.seed(ws, t.conn, bytes),
                // A repeated Listen, or frames a member sent before it was
                // told it is alone.
                Ok(_) | Err(WireError::Unexpected) if t.role == Role::Listen => {}
                Ok(_) | Err(_) => self.drop_socket(ws),
            },
        }
    }

    fn listen(&self, ws: &WebSocket, conn: u64) {
        set_tag(ws, conn, Role::Listen);
        let idle = match *self.phase.borrow() {
            Phase::Live(_) => {
                send(ws, &Authority::ring());
                false
            }
            Phase::Ringing { .. } => false,
            Phase::Idle => true,
        };
        // Two holders listening are two people: the older one's document
        // wins.
        if idle && self.listeners().len() >= 2 {
            self.ring();
        }
    }

    /// Rings the oldest listener. With none, parked hellos are ended.
    fn ring(&self) {
        let Some((oldest, rung)) = self.listeners().into_iter().next() else {
            self.end_parked();
            self.phase.replace(Phase::Idle);
            return;
        };
        send(&oldest, &Authority::ring());
        self.phase.replace(Phase::Ringing { rung, since: now() });
    }

    /// Forgets them too: a closed socket stays listed until its other end
    /// answers, and nobody is to be rung for it.
    fn end_parked(&self) {
        for (ws, conn, _) in self.parked() {
            send(&ws, &Authority::ended());
            close(&ws);
            set_tag(&ws, conn, Role::New);
        }
    }

    fn hello(&self, ws: &WebSocket, conn: u64, hello: &[u8]) {
        let mut phase = self.phase.borrow_mut();
        match &mut *phase {
            Phase::Live(live) => {
                if !live.connect(ws, conn, hello) {
                    close(ws);
                }
            }
            Phase::Ringing { .. } => set_tag(
                ws,
                conn,
                Role::Parked {
                    hello: hello.to_vec(),
                },
            ),
            Phase::Idle => {
                drop(phase);
                if !self.listeners().is_empty() {
                    set_tag(
                        ws,
                        conn,
                        Role::Parked {
                            hello: hello.to_vec(),
                        },
                    );
                    self.ring();
                    return;
                }
                let Some(auth) = self.legacy() else {
                    send(ws, &Authority::ended());
                    close(ws);
                    return;
                };
                let mut live = Live::new(auth);
                if live.connect(ws, conn, hello) {
                    self.go_live(live);
                } else {
                    close(ws);
                }
            }
        }
    }

    /// A `Seed`. With nobody waiting the room does not start: the socket is
    /// told it is alone and listens.
    fn seed(&self, ws: &WebSocket, conn: u64, seed: &[u8]) {
        let mut phase = self.phase.borrow_mut();
        match &mut *phase {
            Phase::Idle => {
                send(ws, &Authority::alone());
                set_tag(ws, conn, Role::Listen);
            }
            Phase::Live(live) => {
                let joined = live.connect(ws, conn, seed);
                drop(phase);
                if !joined {
                    self.drop_socket(ws);
                }
            }
            Phase::Ringing { .. } => {
                drop(phase);
                let Ok(Start { room, client, step }) = Authority::start(seed) else {
                    self.drop_socket(ws);
                    return;
                };
                let mut live = Live::new(room);
                live.add(ws, conn, client);
                live.perform(step);
                for (p, c, hello) in self.parked() {
                    if !live.connect(&p, c, &hello) {
                        close(&p);
                    }
                }
                for (l, _) in self.listeners() {
                    send(&l, &Authority::ring());
                }
                self.go_live(live);
            }
        }
    }

    fn go_live(&self, mut live: Live) {
        live.thin();
        self.phase.replace(Phase::Live(Box::new(live)));
        self.keep_in_memory();
    }

    /// A pending timer keeps the runtime from evicting the object, and its
    /// document with it, while the room is live.
    fn keep_in_memory(&self) {
        let state = Rc::clone(&self.state);
        let live = move || {
            state
                .get_websockets()
                .iter()
                .any(|ws| tag(ws).is_some_and(|t| t.role == Role::Member))
        };
        wasm_bindgen_futures::spawn_local(async move {
            while live() {
                Delay::from(Duration::from_secs(5)).await;
            }
        });
    }

    fn member_frame(&self, ws: &WebSocket, conn: u64, bytes: &[u8]) {
        let mut phase = self.phase.borrow_mut();
        let Phase::Live(live) = &mut *phase else {
            return;
        };
        let Some(&client) = live.conns.get(&conn) else {
            return;
        };
        match live.auth.receive(client, bytes) {
            Ok(step) => live.perform(step),
            Err(_) => {
                drop(phase);
                self.drop_socket(ws);
            }
        }
    }

    /// Closes a socket and forgets it.
    fn drop_socket(&self, ws: &WebSocket) {
        close(ws);
        self.leave(ws);
    }

    fn leave(&self, ws: &WebSocket) {
        let Some(t) = tag(ws) else {
            return;
        };
        set_tag(ws, t.conn, Role::New);
        let mut phase = self.phase.borrow_mut();
        match (&t.role, &mut *phase) {
            (Role::Listen, Phase::Ringing { rung, .. }) if *rung == t.conn => {
                drop(phase);
                self.phase.replace(Phase::Idle);
                if !self.parked().is_empty() || self.listeners().len() >= 2 {
                    self.ring();
                }
            }
            (Role::Member, Phase::Live(live)) => {
                let Some(client) = live.conns.remove(&t.conn) else {
                    return;
                };
                live.members.remove(&client);
                let step = live.auth.disconnect(client);
                live.perform(step);
                live.thin();
                if live.members.is_empty() {
                    drop(phase);
                    self.end_session();
                }
            }
            _ => {}
        }
    }

    /// Drops the document. The member left, if any, listens again.
    fn end_session(&self) {
        if let Phase::Live(live) = self.phase.replace(Phase::Idle) {
            for ws in live.members.values() {
                send(ws, &Authority::alone());
                if let Some(t) = tag(ws) {
                    set_tag(ws, t.conn, Role::Listen);
                }
            }
        }
    }

    /// Runs a deadline that has passed.
    fn expire(&self) {
        let due = self.deadline().is_some_and(|at| at <= now());
        if !due {
            return;
        }
        let rung = match &*self.phase.borrow() {
            Phase::Ringing { rung, .. } => Some(*rung),
            _ => None,
        };
        match rung {
            Some(rung) => {
                self.end_parked();
                if let Some((ws, _)) = self.listeners().into_iter().find(|(_, c)| *c == rung) {
                    self.drop_socket(&ws);
                }
                self.phase.replace(Phase::Idle);
                if self.listeners().len() >= 2 {
                    self.ring();
                }
            }
            None => self.end_session(),
        }
    }

    fn deadline(&self) -> Option<f64> {
        match &*self.phase.borrow() {
            Phase::Idle => None,
            Phase::Ringing { since, .. } => Some(since + RING.as_millis() as f64),
            Phase::Live(live) => live.thinned.map(|t| t + GRACE.as_millis() as f64),
        }
    }

    /// Points the alarm at the next deadline, if that has changed: this runs
    /// at every message, and each time the alarm is set is billed as a row
    /// written.
    async fn settle(&self) -> Result<()> {
        let deadline = self.deadline();
        if self.alarm.replace(deadline) == deadline {
            return Ok(());
        }
        let storage = self.state.storage();
        let settled = match deadline {
            Some(at) => storage.set_alarm((at - now()).max(0.0) as i64).await,
            None => storage.delete_alarm().await,
        };
        if settled.is_err() {
            self.alarm.set(None);
        }
        settled
    }

    /// The room older versions saved here, if any. Unreadable means none.
    fn legacy(&self) -> Option<Authority> {
        let read = || -> Result<Option<Authority>> {
            let tables = self.blobs(
                "SELECT CAST(name AS BLOB) FROM sqlite_master WHERE type = 'table' AND name IN ('log', 'part', 'snapshot')",
            )?;
            if tables.len() < 3 {
                return Ok(None);
            }
            let snapshot = self
                .blobs(
                    "SELECT bytes FROM part WHERE gen = (SELECT MAX(gen) FROM snapshot) ORDER BY i",
                )?
                .concat();
            let log = self.blobs("SELECT rec FROM log ORDER BY seq")?;
            if snapshot.is_empty() && log.is_empty() {
                return Ok(None);
            }
            let snapshot = (!snapshot.is_empty()).then_some(snapshot);
            Authority::restore(snapshot.as_deref(), log.iter().map(Vec::as_slice))
                .map(Some)
                .map_err(|c| worker::Error::RustError(format!("corrupt {c:?}")))
        };
        read().unwrap_or_else(|why| {
            console_error!("saved room unreadable: {why}");
            None
        })
    }

    fn blobs(&self, query: &str) -> Result<Vec<Vec<u8>>> {
        self.sql
            .exec(query, None)?
            .raw()
            .map(|row| match row?.pop() {
                Some(SqlStorageValue::Blob(b)) => Ok(b),
                Some(SqlStorageValue::Null) | None => Ok(Vec::new()),
                other => Err(worker::Error::RustError(format!("not a blob: {other:?}"))),
            })
            .collect()
    }
}

impl Live {
    fn new(auth: Authority) -> Live {
        Live {
            auth,
            members: HashMap::new(),
            conns: HashMap::new(),
            thinned: None,
        }
    }

    /// Welcomes a first frame. False when the room refused it.
    fn connect(&mut self, ws: &WebSocket, conn: u64, first: &[u8]) -> bool {
        let Ok((client, step)) = self.auth.connect(first) else {
            return false;
        };
        self.add(ws, conn, client);
        self.perform(step);
        self.thin();
        true
    }

    fn add(&mut self, ws: &WebSocket, conn: u64, client: ClientId) {
        set_tag(ws, conn, Role::Member);
        self.conns.insert(conn, client);
        if let Some(old) = self.members.insert(client, ws.clone()) {
            if let Some(t) = tag(&old) {
                self.conns.remove(&t.conn);
                set_tag(&old, t.conn, Role::New);
            }
            let _ = old.close(Some(1000), Some("replaced"));
        }
    }

    /// Starts the grace period when one member is left, and stops it when
    /// a second is back.
    fn thin(&mut self) {
        if self.members.len() >= 2 {
            self.thinned = None;
        } else if self.thinned.is_none() {
            self.thinned = Some(now());
        }
    }

    /// Sends what one step asks. Its log record, if any, is not kept.
    fn perform(&self, step: Step) {
        for (to, frame) in step.send {
            match to {
                To::One(c) => self.members.get(&c).into_iter().for_each(|ws| send(ws, &frame)),
                To::AllExcept(c) => self
                    .members
                    .iter()
                    .filter(|(id, _)| **id != c)
                    .for_each(|(_, ws)| send(ws, &frame)),
            }
        }
    }
}
