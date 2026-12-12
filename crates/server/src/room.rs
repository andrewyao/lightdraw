//! Rooms: one tokio task per room name in use, each the only owner of its
//! `Authority`. Sockets talk to a room through its channel.
//!
//! A room holds a document only while two or more people are in it. A
//! holder who invites keeps an idle socket that sent `Listen`; it carries no
//! document. When a `Hello` arrives, or a second holder listens, the oldest
//! listener is sent `Ring` and answers with a `Seed` that starts the room.
//! Every other listener is then rung and joins. When the room is down to
//! one member for `grace`, that member is sent `Alone`, the document is
//! dropped, and its socket listens again. Nothing is written to disk. A
//! room saved by an older server is read, as if seeded, when a `Hello`
//! finds nobody listening.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use doc::{Authority, ClientId, Frame, Opening, Start, Step, To, WireError};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::legacy;

/// A room name that passed `^[a-z0-9-]{1,64}$`. Safe as a directory name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RoomName(String);

impl RoomName {
    pub fn parse(s: &str) -> Option<RoomName> {
        let ok = (1..=64).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        ok.then(|| RoomName(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Identifies one socket. A resumed `ClientId` can move to a new socket, so
/// the room keys sockets by this, never by client.
pub type ConnId = u64;

/// What a room tells one socket.
#[derive(Debug)]
pub enum Out {
    Frame(Bytes),
    Close,
}

#[derive(Debug)]
enum Cmd {
    Join {
        conn: ConnId,
        first: Bytes,
        out: mpsc::UnboundedSender<Out>,
        /// `Err` means the room refused this socket, after queueing any reply
        /// on `out`. A dropped reply means the room stopped first, and the
        /// caller retries.
        reply: oneshot::Sender<Result<(), ()>>,
    },
    Frame {
        conn: ConnId,
        bytes: Bytes,
    },
    Leave {
        conn: ConnId,
    },
    Shutdown,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Where older servers saved rooms. Only read.
    pub data: PathBuf,
    /// How long a room down to one member lasts, so a reload does not end
    /// it.
    pub grace: Duration,
    /// How long a ring waits for its `Seed`.
    pub ring: Duration,
}

/// The live rooms. The lock guards only this map, never an `Authority`.
#[derive(Clone, Debug)]
pub struct Rooms(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    config: Config,
    state: Mutex<Registry>,
    /// Rooms holding a document.
    sessions: AtomicUsize,
}

#[derive(Debug, Default)]
struct Registry {
    live: HashMap<RoomName, Live>,
    next_epoch: u64,
    next_conn: ConnId,
    closed: bool,
}

#[derive(Debug)]
struct Live {
    epoch: u64,
    tx: mpsc::UnboundedSender<Cmd>,
    task: JoinHandle<()>,
}

/// A socket's handle on its room after a successful join.
#[derive(Debug)]
pub struct Member {
    pub conn: ConnId,
    tx: mpsc::UnboundedSender<Cmd>,
}

impl Member {
    /// False once the room has stopped.
    pub fn frame(&self, bytes: Bytes) -> bool {
        self.tx
            .send(Cmd::Frame {
                conn: self.conn,
                bytes,
            })
            .is_ok()
    }

    pub fn leave(&self) {
        let _ = self.tx.send(Cmd::Leave { conn: self.conn });
    }
}

impl Rooms {
    pub fn new(config: Config) -> Rooms {
        Rooms(Arc::new(Shared {
            config,
            state: Mutex::new(Registry::default()),
            sessions: AtomicUsize::new(0),
        }))
    }

    /// Hands a socket's first frame to its room, starting the room's task if
    /// needed. `None` means refused: a bad first frame, a session that ended,
    /// or shutdown. A refused socket may still have frames queued on `out`.
    pub async fn join(
        &self,
        room: &RoomName,
        first: Bytes,
        out: mpsc::UnboundedSender<Out>,
    ) -> Option<Member> {
        let conn = {
            let mut reg = self.0.state.lock().expect("registry lock");
            reg.next_conn += 1;
            reg.next_conn
        };
        loop {
            let (epoch, tx) = self.live(room)?;
            let (reply, answer) = oneshot::channel();
            let join = Cmd::Join {
                conn,
                first: first.clone(),
                out: out.clone(),
                reply,
            };
            if tx.send(join).is_err() {
                self.forget(room, epoch);
                continue;
            }
            match answer.await {
                Ok(Ok(())) => return Some(Member { conn, tx }),
                Ok(Err(())) => return None,
                Err(_) => self.forget(room, epoch),
            }
        }
    }

    /// Stops every room: closes its sockets and waits for its task. Later
    /// joins are refused.
    pub async fn shutdown(&self) {
        let live: Vec<Live> = {
            let mut reg = self.0.state.lock().expect("registry lock");
            reg.closed = true;
            reg.live.drain().map(|(_, l)| l).collect()
        };
        for l in &live {
            let _ = l.tx.send(Cmd::Shutdown);
        }
        for l in live {
            let _ = l.task.await;
        }
    }

    /// Rooms with a running task: one holding a document, sockets
    /// listening, or a socket just refused.
    pub fn live_count(&self) -> usize {
        self.0.state.lock().expect("registry lock").live.len()
    }

    /// Rooms holding a document.
    pub fn sessions(&self) -> usize {
        self.0.sessions.load(Ordering::Relaxed)
    }

    fn live(&self, room: &RoomName) -> Option<(u64, mpsc::UnboundedSender<Cmd>)> {
        let mut reg = self.0.state.lock().expect("registry lock");
        if reg.closed {
            return None;
        }
        if let Some(l) = reg.live.get(room) {
            return Some((l.epoch, l.tx.clone()));
        }
        reg.next_epoch += 1;
        let epoch = reg.next_epoch;
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(self.clone(), room.clone(), epoch, rx));
        reg.live.insert(
            room.clone(),
            Live {
                epoch,
                tx: tx.clone(),
                task,
            },
        );
        Some((epoch, tx))
    }

    /// Drops the registry entry for `room` if it is still generation `epoch`.
    fn forget(&self, room: &RoomName, epoch: u64) {
        let mut reg = self.0.state.lock().expect("registry lock");
        if reg.live.get(room).is_some_and(|l| l.epoch == epoch) {
            reg.live.remove(room);
        }
    }

    /// Removes this room from the registry unless more commands are queued.
    /// Commands that slip in after this are dropped, and a dropped `Join`
    /// reply makes the joiner start a fresh room.
    fn retire(&self, room: &RoomName, epoch: u64, rx: &mpsc::UnboundedReceiver<Cmd>) -> bool {
        let mut reg = self.0.state.lock().expect("registry lock");
        if !rx.is_empty() {
            return false;
        }
        if reg.live.get(room).is_some_and(|l| l.epoch == epoch) {
            reg.live.remove(room);
        }
        true
    }
}

struct Socket {
    conn: ConnId,
    out: mpsc::UnboundedSender<Out>,
}

impl Socket {
    fn send(&self, frame: &Frame) {
        let _ = self
            .out
            .send(Out::Frame(Bytes::copy_from_slice(frame.as_bytes())));
    }

    fn close(&self) {
        let _ = self.out.send(Out::Close);
    }
}

/// A `Hello` waiting for a listener's `Seed`. Its join is answered once the
/// room starts or the wait times out.
struct Parked {
    socket: Socket,
    first: Bytes,
    reply: oneshot::Sender<Result<(), ()>>,
}

struct Room {
    rooms: Rooms,
    name: RoomName,
    /// Holders' idle sockets, oldest first. They carry no document.
    listeners: Vec<Socket>,
    phase: Phase,
}

enum Phase {
    /// No document. Nobody asked for one, or nobody but listeners.
    Idle,
    /// Someone wants the document and `rung`, the oldest listener, was
    /// asked for it. `parked` may be empty when a second listener asked.
    Ringing {
        rung: ConnId,
        parked: Vec<Parked>,
        since: Instant,
    },
    Live(Box<Session>),
}

struct Session {
    auth: Authority,
    members: HashMap<ClientId, Socket>,
    conns: HashMap<ConnId, ClientId>,
    /// Since when one member is left. With none the room ends at once.
    thinned: Option<Instant>,
}

async fn run(rooms: Rooms, name: RoomName, epoch: u64, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let mut room = Room {
        rooms: rooms.clone(),
        name: name.clone(),
        listeners: Vec::new(),
        phase: Phase::Idle,
    };
    loop {
        if room.empty() {
            if rooms.retire(&name, epoch, &rx) {
                return;
            }
        } else if room.deadline().is_some_and(|at| at <= Instant::now()) {
            // Before any queued command, so a listener is never rung into
            // a room whose grace already ran out.
            room.expire();
            continue;
        }
        let cmd = match room.deadline() {
            None => rx.recv().await,
            Some(at) => match tokio::time::timeout_at(at, rx.recv()).await {
                Ok(cmd) => cmd,
                Err(_) => continue,
            },
        };
        match cmd {
            Some(Cmd::Shutdown) | None => {
                room.close_all();
                return;
            }
            Some(cmd) => room.handle(cmd),
        }
    }
}

impl Room {
    /// When `expire` is next due.
    fn deadline(&self) -> Option<Instant> {
        let config = &self.rooms.0.config;
        match &self.phase {
            Phase::Idle => None,
            Phase::Ringing { since, .. } => Some(*since + config.ring),
            Phase::Live(s) => s.thinned.map(|t| t + config.grace),
        }
    }

    fn empty(&self) -> bool {
        matches!(self.phase, Phase::Idle) && self.listeners.is_empty()
    }

    /// A deadline passed. A ring nobody answered ends its parked hellos and
    /// drops the silent listener; a room down to one member for the grace
    /// period sends it `Alone` and drops the document.
    fn expire(&mut self) {
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Idle => {}
            Phase::Ringing { rung, parked, .. } => {
                warn!(room = self.name.as_str(), conn = rung, "no answer to ring");
                end(parked);
                if let Some(s) = self.take_listener(rung) {
                    s.close();
                }
                self.ring_if_wanted();
            }
            Phase::Live(s) => self.end_session(*s),
        }
    }

    /// Drops the document. The member left, if any, listens again.
    fn end_session(&mut self, s: Session) {
        self.rooms.0.sessions.fetch_sub(1, Ordering::Relaxed);
        info!(room = self.name.as_str(), "session ended");
        for (_, last) in s.members {
            last.send(&Authority::alone());
            self.listeners.push(last);
        }
        self.phase = Phase::Idle;
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Join {
                conn,
                first,
                out,
                reply,
            } => {
                let socket = Socket { conn, out };
                match Authority::opening(&first) {
                    Err(why) => {
                        warn!(
                            room = self.name.as_str(),
                            conn,
                            ?why,
                            "rejected first frame"
                        );
                        let _ = reply.send(Err(()));
                    }
                    Ok(Opening::Listen) => {
                        let _ = reply.send(Ok(()));
                        self.listen(socket);
                    }
                    Ok(Opening::Seed) => {
                        let ok = self.seed(socket, &first);
                        let _ = reply.send(if ok { Ok(()) } else { Err(()) });
                    }
                    Ok(Opening::Hello) => self.hello(Parked {
                        socket,
                        first,
                        reply,
                    }),
                }
            }
            Cmd::Frame { conn, bytes } => self.frame(conn, &bytes),
            Cmd::Leave { conn } => self.leave(conn),
            Cmd::Shutdown => {}
        }
    }

    fn listen(&mut self, socket: Socket) {
        info!(room = self.name.as_str(), conn = socket.conn, "listening");
        if let Phase::Live(_) = self.phase {
            socket.send(&Authority::ring());
        }
        self.listeners.push(socket);
        if let Phase::Idle = self.phase {
            self.ring_if_wanted();
        }
    }

    /// Starts ringing from `Idle` when two holders listen: they are two
    /// people, and the older one's document wins.
    fn ring_if_wanted(&mut self) {
        if self.listeners.len() >= 2 {
            self.ring(Vec::new());
        }
    }

    /// Rings the oldest listener for `parked`. With no listener left the
    /// hellos are told the session ended.
    fn ring(&mut self, parked: Vec<Parked>) {
        let Some(oldest) = self.listeners.first() else {
            end(parked);
            self.phase = Phase::Idle;
            return;
        };
        info!(room = self.name.as_str(), conn = oldest.conn, "ringing");
        oldest.send(&Authority::ring());
        self.phase = Phase::Ringing {
            rung: oldest.conn,
            parked,
            since: Instant::now(),
        };
    }

    fn hello(&mut self, p: Parked) {
        match &mut self.phase {
            Phase::Live(s) => {
                let joined = s.connect(p.socket, &p.first);
                let _ = p.reply.send(if joined { Ok(()) } else { Err(()) });
            }
            Phase::Ringing { parked, .. } => parked.push(p),
            Phase::Idle if !self.listeners.is_empty() => self.ring(vec![p]),
            Phase::Idle => match self.legacy() {
                Some(auth) => {
                    info!(
                        room = self.name.as_str(),
                        "session started from saved files"
                    );
                    let mut s = Session::new(auth);
                    let joined = s.connect(p.socket, &p.first);
                    let _ = p.reply.send(if joined { Ok(()) } else { Err(()) });
                    self.go_live(s);
                }
                None => {
                    info!(room = self.name.as_str(), "nobody holds it, ended");
                    end(vec![p]);
                }
            },
        }
    }

    /// A `Seed`, first or from a listener. With nobody waiting the room
    /// does not start: the socket is told it is alone and listens. False
    /// when the seed was malformed.
    fn seed(&mut self, socket: Socket, seed: &[u8]) -> bool {
        match &mut self.phase {
            Phase::Idle => {
                socket.send(&Authority::alone());
                if !self.listeners.iter().any(|l| l.conn == socket.conn) {
                    self.listeners.push(socket);
                }
                true
            }
            Phase::Live(s) => {
                self.listeners.retain(|l| l.conn != socket.conn);
                s.connect(socket, seed)
            }
            Phase::Ringing { .. } => {
                let Ok(Start { room, client, step }) = Authority::start(seed) else {
                    warn!(
                        room = self.name.as_str(),
                        conn = socket.conn,
                        "malformed seed"
                    );
                    return false;
                };
                let Phase::Ringing { parked, .. } = std::mem::replace(&mut self.phase, Phase::Idle)
                else {
                    unreachable!("matched above");
                };
                info!(
                    room = self.name.as_str(),
                    conn = socket.conn,
                    "session started from a seed"
                );
                self.listeners.retain(|l| l.conn != socket.conn);
                let mut s = Session::new(room);
                s.add(client, socket);
                s.perform(step);
                for p in parked {
                    let joined = s.connect(p.socket, &p.first);
                    let _ = p.reply.send(if joined { Ok(()) } else { Err(()) });
                }
                for l in &self.listeners {
                    l.send(&Authority::ring());
                }
                self.go_live(s);
                true
            }
        }
    }

    fn go_live(&mut self, mut s: Session) {
        s.thin();
        self.rooms.0.sessions.fetch_add(1, Ordering::Relaxed);
        self.phase = Phase::Live(Box::new(s));
    }

    fn frame(&mut self, conn: ConnId, bytes: &[u8]) {
        if let Phase::Live(s) = &mut self.phase
            && s.conns.contains_key(&conn)
        {
            if let Err(why) = s.receive(conn, bytes) {
                warn!(
                    room = self.name.as_str(),
                    conn,
                    ?why,
                    "protocol error, closing socket"
                );
                self.leave(conn);
            }
            return;
        }
        if !self.listeners.iter().any(|l| l.conn == conn) {
            return;
        }
        match Authority::opening(bytes) {
            Ok(Opening::Seed) => {
                let socket = self.take_listener(conn).expect("checked above");
                if !self.seed(socket, bytes) {
                    self.leave(conn);
                }
            }
            // A repeated Listen, or frames a member sent before it was
            // told it is alone.
            Ok(Opening::Listen | Opening::Hello) | Err(WireError::Unexpected) => {}
            Err(why) => {
                warn!(
                    room = self.name.as_str(),
                    conn,
                    ?why,
                    "protocol error, closing socket"
                );
                self.leave(conn);
            }
        }
    }

    fn take_listener(&mut self, conn: ConnId) -> Option<Socket> {
        let at = self.listeners.iter().position(|l| l.conn == conn)?;
        Some(self.listeners.remove(at))
    }

    fn leave(&mut self, conn: ConnId) {
        if let Some(s) = self.take_listener(conn) {
            s.close();
            info!(room = self.name.as_str(), conn, "listener left");
            if let Phase::Ringing { rung, .. } = self.phase
                && rung == conn
            {
                let Phase::Ringing { parked, .. } = std::mem::replace(&mut self.phase, Phase::Idle)
                else {
                    unreachable!("matched above");
                };
                if parked.is_empty() {
                    self.ring_if_wanted();
                } else {
                    self.ring(parked);
                }
            }
            return;
        }
        if let Phase::Live(s) = &mut self.phase
            && let Some(client) = s.conns.remove(&conn)
        {
            if let Some(socket) = s.members.remove(&client) {
                socket.close();
            }
            info!(
                room = self.name.as_str(),
                conn,
                client = client.get(),
                "disconnect"
            );
            let step = s.auth.disconnect(client);
            s.perform(step);
            s.thin();
            if s.members.is_empty() {
                let Phase::Live(s) = std::mem::replace(&mut self.phase, Phase::Idle) else {
                    unreachable!("matched above");
                };
                self.end_session(*s);
            }
        }
    }

    fn legacy(&self) -> Option<Authority> {
        legacy::restore(&self.rooms.0.config.data.join(self.name.as_str())).unwrap_or_else(|why| {
            warn!(room = self.name.as_str(), %why, "saved room unreadable");
            None
        })
    }

    fn close_all(&mut self) {
        for l in self.listeners.drain(..) {
            l.close();
        }
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Idle => {}
            Phase::Ringing { parked, .. } => {
                for p in parked {
                    p.socket.close();
                }
            }
            Phase::Live(s) => {
                self.rooms.0.sessions.fetch_sub(1, Ordering::Relaxed);
                for m in s.members.values() {
                    m.close();
                }
            }
        }
    }
}

/// Tells parked hellos that nobody answered.
fn end(parked: Vec<Parked>) {
    for p in parked {
        p.socket.send(&Authority::ended());
        let _ = p.reply.send(Err(()));
    }
}

impl Session {
    fn new(auth: Authority) -> Session {
        Session {
            auth,
            members: HashMap::new(),
            conns: HashMap::new(),
            thinned: None,
        }
    }

    /// Welcomes a first frame. False when the room refused it.
    fn connect(&mut self, socket: Socket, first: &[u8]) -> bool {
        match self.auth.connect(first) {
            Ok((client, step)) => {
                info!(conn = socket.conn, client = client.get(), "connect");
                self.add(client, socket);
                self.perform(step);
                self.thin();
                true
            }
            Err(why) => {
                warn!(conn = socket.conn, ?why, "rejected first frame");
                false
            }
        }
    }

    fn add(&mut self, client: ClientId, socket: Socket) {
        self.conns.insert(socket.conn, client);
        if let Some(old) = self.members.insert(client, socket) {
            self.conns.remove(&old.conn);
            old.close();
        }
    }

    fn receive(&mut self, conn: ConnId, bytes: &[u8]) -> Result<(), WireError> {
        let client = self.conns[&conn];
        let step = self.auth.receive(client, bytes)?;
        self.perform(step);
        Ok(())
    }

    /// Starts the grace period when one member is left, and stops
    /// it when a second is back.
    fn thin(&mut self) {
        if self.members.len() >= 2 {
            self.thinned = None;
        } else {
            self.thinned.get_or_insert_with(Instant::now);
        }
    }

    /// Sends what one step asks. Its log record, if any, is not kept.
    fn perform(&self, step: Step) {
        for (to, frame) in step.send {
            match to {
                To::One(c) => self
                    .members
                    .get(&c)
                    .into_iter()
                    .for_each(|s| s.send(&frame)),
                To::AllExcept(c) => self
                    .members
                    .iter()
                    .filter(|(id, _)| **id != c)
                    .for_each(|(_, s)| s.send(&frame)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RoomName;

    #[test]
    fn room_names_match_the_route_pattern() {
        for ok in ["a", "room-1", "0", &"x".repeat(64)] {
            assert!(RoomName::parse(ok).is_some(), "{ok}");
        }
        for bad in ["", "Room", "a_b", "a/b", "..", "é", &"x".repeat(65)] {
            assert!(RoomName::parse(bad).is_none(), "{bad}");
        }
    }
}
