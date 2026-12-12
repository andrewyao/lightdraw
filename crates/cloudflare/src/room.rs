//! One lightdraw room: the Cloudflare port of `crates/server`'s room task.
//!
//! The object holds a document only while a session is live. A `Seed`
//! starts the session; a `Hello` with no session live is told it ended.
//! After the last socket leaves, an alarm ends the session `GRACE` later
//! unless someone joined meanwhile. If the runtime evicts the object first,
//! the session simply ended sooner. Nothing is written to storage. A room
//! that older versions saved in the object's SQLite is read, as if seeded,
//! when a `Hello` finds no session.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use doc::{Authority, ClientId, Opening, Start, Step, To};
use futures::StreamExt;
use worker::{
    DurableObject, Env, Request, Response, Result, SqlStorage, SqlStorageValue, State, Storage,
    WebSocket, WebSocketPair, WebsocketEvent, console_error, durable_object, wasm_bindgen_futures,
};

/// How long a session outlives its last socket.
const GRACE: Duration = Duration::from_secs(60);

pub fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[durable_object(alarm)]
pub struct Room {
    shared: Rc<Shared>,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Room").finish_non_exhaustive()
    }
}

impl DurableObject for Room {
    fn new(state: State, _env: Env) -> Self {
        let storage = state.storage();
        Room {
            shared: Rc::new(Shared {
                sql: storage.sql(),
                storage,
                live: RefCell::new(None),
                next_conn: Cell::new(0),
            }),
        }
    }

    async fn fetch(&self, _req: Request) -> Result<Response> {
        let pair = WebSocketPair::new()?;
        pair.server.accept()?;
        // Recent compatibility dates deliver binary frames as `Blob`, which
        // Rust cannot read synchronously.
        worker::js_sys::Reflect::set(
            pair.server.as_ref(),
            &"binaryType".into(),
            &"arraybuffer".into(),
        )?;
        wasm_bindgen_futures::spawn_local(serve(self.shared.clone(), pair.server));
        Response::from_websocket(pair.client)
    }

    /// The grace period after the last socket left is over. A join since
    /// then keeps the session.
    async fn alarm(&self) -> Result<Response> {
        let mut slot = self.shared.live.borrow_mut();
        if slot.as_ref().is_some_and(|l| l.clients.is_empty()) {
            *slot = None;
        }
        Response::empty()
    }
}

/// Identifies one socket. A resumed `ClientId` can move to a new socket, so
/// sockets are keyed by this, never by client.
type ConnId = u64;

struct Shared {
    storage: Storage,
    sql: SqlStorage,
    live: RefCell<Option<Live>>,
    next_conn: Cell<ConnId>,
}

struct Live {
    auth: Authority,
    clients: HashMap<ClientId, (ConnId, WebSocket)>,
    conns: HashMap<ConnId, ClientId>,
}

/// Pumps one socket. Its first binary frame is a hello or a seed. A text
/// frame or a protocol error closes this socket only.
async fn serve(shared: Rc<Shared>, ws: WebSocket) {
    let conn = shared.next_conn.get() + 1;
    shared.next_conn.set(conn);
    let Ok(mut events) = ws.events() else { return };
    let first = match events.next().await {
        Some(Ok(WebsocketEvent::Message(m))) => m.bytes(),
        _ => None,
    };
    let joined = first.is_some_and(|f| shared.join(conn, &f, &ws));
    if joined {
        while let Some(Ok(WebsocketEvent::Message(m))) = events.next().await {
            match m.bytes() {
                Some(bytes) if shared.frame(conn, &bytes) => {}
                _ => break,
            }
        }
        if shared.leave(conn)
            && let Err(why) = shared.storage.set_alarm(GRACE).await
        {
            console_error!("grace alarm failed, ending the session now: {why}");
            shared.live.borrow_mut().take();
        }
    }
    let _ = ws.close(Some(1000), None::<&str>);
}

impl Shared {
    /// False once this socket should close. A `Hello` with no session live
    /// is sent `Ended` first.
    fn join(&self, conn: ConnId, first: &[u8], ws: &WebSocket) -> bool {
        let mut slot = self.live.borrow_mut();
        let joined = match slot.as_mut() {
            Some(live) => live.auth.connect(first).ok(),
            None => match Authority::opening(first) {
                Err(_) | Ok(Opening::Listen) => None,
                Ok(Opening::Seed) => Authority::start(first).ok().map(|s| {
                    let Start { room, client, step } = s;
                    *slot = Some(Live::new(room));
                    (client, step)
                }),
                Ok(Opening::Hello) => match self.legacy() {
                    Some(mut auth) => {
                        let joined = auth.connect(first).ok();
                        *slot = Some(Live::new(auth));
                        joined
                    }
                    None => {
                        let _ = ws.send_with_bytes(Authority::ended().as_bytes());
                        None
                    }
                },
            },
        };
        let (Some((client, step)), Some(live)) = (joined, slot.as_mut()) else {
            return false;
        };
        if let Some((old, old_ws)) = live.clients.insert(client, (conn, ws.clone())) {
            live.conns.remove(&old);
            let _ = old_ws.close(Some(1000), Some("replaced"));
        }
        live.conns.insert(conn, client);
        live.perform(step);
        true
    }

    /// False once this socket should close.
    fn frame(&self, conn: ConnId, bytes: &[u8]) -> bool {
        let mut slot = self.live.borrow_mut();
        let Some(live) = slot.as_mut() else {
            return false;
        };
        let Some(&client) = live.conns.get(&conn) else {
            return true;
        };
        match live.auth.receive(client, bytes) {
            Ok(step) => {
                live.perform(step);
                true
            }
            Err(_) => false,
        }
    }

    /// True when the session has no sockets left.
    fn leave(&self, conn: ConnId) -> bool {
        let mut slot = self.live.borrow_mut();
        let Some(live) = slot.as_mut() else {
            return false;
        };
        let Some(client) = live.conns.remove(&conn) else {
            return false;
        };
        live.clients.remove(&client);
        let step = live.auth.disconnect(client);
        live.perform(step);
        live.clients.is_empty()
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
            clients: HashMap::new(),
            conns: HashMap::new(),
        }
    }

    /// Sends what one step asks. Its log record, if any, is not kept.
    fn perform(&self, step: Step) {
        for (to, frame) in step.send {
            let bytes = frame.as_bytes();
            let send = |ws: &WebSocket| {
                let _ = ws.send_with_bytes(bytes);
            };
            match to {
                To::One(c) => self
                    .clients
                    .get(&c)
                    .into_iter()
                    .for_each(|(_, ws)| send(ws)),
                To::AllExcept(c) => self
                    .clients
                    .iter()
                    .filter(|(id, _)| **id != c)
                    .for_each(|(_, (_, ws))| send(ws)),
            }
        }
    }
}
