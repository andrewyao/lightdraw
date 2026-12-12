//! Rooms: one tokio task per room name in use, each the only owner of its
//! `Authority`. Sockets talk to a room through its channel.
//!
//! A room holds a document only while a session is live. A `Seed` starts
//! the session; a `Hello` with no session live is told it ended. After the
//! last socket leaves, the session lasts `grace` longer so a reload or a
//! dropped connection can come back, then the document is dropped. Nothing
//! is written to disk. A room saved by an older server is read once, as if
//! seeded, when a `Hello` finds no session.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use doc::{Authority, ClientId, Opening, Start, Step, To, WireError};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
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
    /// How long a session outlives its last socket.
    pub grace: Duration,
}

/// The live rooms. The lock guards only this map, never an `Authority`.
#[derive(Clone, Debug)]
pub struct Rooms(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    config: Config,
    state: Mutex<Registry>,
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

    /// Rooms with a running task: a live session, one in its grace period,
    /// or one just refusing a socket.
    pub fn live_count(&self) -> usize {
        self.0.state.lock().expect("registry lock").live.len()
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

struct Room {
    name: RoomName,
    /// Some while a session is live.
    auth: Option<Authority>,
    clients: HashMap<ClientId, Socket>,
    conns: HashMap<ConnId, ClientId>,
}

async fn run(rooms: Rooms, name: RoomName, epoch: u64, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let config = &rooms.0.config;
    let mut room = Room {
        name: name.clone(),
        auth: None,
        clients: HashMap::new(),
        conns: HashMap::new(),
    };
    loop {
        let cmd = if room.clients.is_empty() {
            let wait = if room.auth.is_some() {
                config.grace
            } else {
                Duration::ZERO
            };
            match tokio::time::timeout(wait, rx.recv()).await {
                Ok(cmd) => cmd,
                Err(_) => {
                    if room.auth.take().is_some() {
                        info!(room = name.as_str(), "session ended");
                    }
                    if rooms.retire(&name, epoch, &rx) {
                        return;
                    }
                    continue;
                }
            }
        } else {
            rx.recv().await
        };
        match cmd {
            Some(Cmd::Shutdown) | None => {
                room.close_all();
                return;
            }
            Some(cmd) => room.handle(cmd, config),
        }
    }
}

impl Room {
    fn handle(&mut self, cmd: Cmd, config: &Config) {
        match cmd {
            Cmd::Join {
                conn,
                first,
                out,
                reply,
            } => match self.connect(&first, &out, config) {
                Err(why) => {
                    warn!(
                        room = self.name.as_str(),
                        conn,
                        ?why,
                        "rejected first frame"
                    );
                    let _ = reply.send(Err(()));
                }
                Ok(None) => {
                    info!(room = self.name.as_str(), conn, "no session, ended");
                    let _ = reply.send(Err(()));
                }
                Ok(Some((client, step))) => {
                    if let Some(old) = self.clients.insert(client, Socket { conn, out }) {
                        self.conns.remove(&old.conn);
                        let _ = old.out.send(Out::Close);
                    }
                    self.conns.insert(conn, client);
                    let _ = reply.send(Ok(()));
                    info!(
                        room = self.name.as_str(),
                        conn,
                        client = client.get(),
                        "connect"
                    );
                    self.perform(step);
                }
            },
            Cmd::Frame { conn, bytes } => {
                let (Some(&client), Some(auth)) = (self.conns.get(&conn), self.auth.as_mut())
                else {
                    return;
                };
                match auth.receive(client, &bytes) {
                    Ok(step) => self.perform(step),
                    Err(why) => {
                        warn!(
                            room = self.name.as_str(),
                            conn,
                            client = client.get(),
                            ?why,
                            "protocol error, closing socket"
                        );
                        if let Some(s) = self.clients.get(&client) {
                            let _ = s.out.send(Out::Close);
                        }
                        self.leave(conn);
                    }
                }
            }
            Cmd::Leave { conn } => self.leave(conn),
            Cmd::Shutdown => {}
        }
    }

    /// Welcomes a first frame into the live session, or starts one. `None`
    /// means no session is live and none could start; the `Ended` reply is
    /// already queued on `out`.
    fn connect(
        &mut self,
        first: &[u8],
        out: &mpsc::UnboundedSender<Out>,
        config: &Config,
    ) -> Result<Option<(ClientId, Step)>, WireError> {
        if let Some(auth) = &mut self.auth {
            return auth.connect(first).map(Some);
        }
        match Authority::opening(first)? {
            Opening::Listen => Err(WireError::Unexpected),
            Opening::Seed => {
                let Start { room, client, step } = Authority::start(first)?;
                info!(room = self.name.as_str(), "session started from a seed");
                self.auth = Some(room);
                Ok(Some((client, step)))
            }
            Opening::Hello => match self.legacy(config) {
                Some(mut auth) => {
                    let joined = auth.connect(first)?;
                    info!(
                        room = self.name.as_str(),
                        "session started from saved files"
                    );
                    self.auth = Some(auth);
                    Ok(Some(joined))
                }
                None => {
                    let ended = Authority::ended();
                    let _ = out.send(Out::Frame(Bytes::copy_from_slice(ended.as_bytes())));
                    Ok(None)
                }
            },
        }
    }

    fn legacy(&self, config: &Config) -> Option<Authority> {
        legacy::restore(&config.data.join(self.name.as_str())).unwrap_or_else(|why| {
            warn!(room = self.name.as_str(), %why, "saved room unreadable");
            None
        })
    }

    fn leave(&mut self, conn: ConnId) {
        let Some(client) = self.conns.remove(&conn) else {
            return;
        };
        self.clients.remove(&client);
        info!(
            room = self.name.as_str(),
            conn,
            client = client.get(),
            "disconnect"
        );
        if let Some(auth) = &mut self.auth {
            let step = auth.disconnect(client);
            self.perform(step);
        }
    }

    /// Sends what one step asks. Its log record, if any, is not kept.
    fn perform(&self, step: Step) {
        for (to, frame) in step.send {
            let bytes = Bytes::copy_from_slice(frame.as_bytes());
            let send = |s: &Socket| {
                let _ = s.out.send(Out::Frame(bytes.clone()));
            };
            match to {
                To::One(c) => self.clients.get(&c).into_iter().for_each(send),
                To::AllExcept(c) => self
                    .clients
                    .iter()
                    .filter(|(id, _)| **id != c)
                    .for_each(|(_, s)| send(s)),
            }
        }
    }

    fn close_all(&mut self) {
        for s in self.clients.values() {
            let _ = s.out.send(Out::Close);
        }
        self.clients.clear();
        self.conns.clear();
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
