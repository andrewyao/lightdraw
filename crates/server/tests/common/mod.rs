//! A real server on 127.0.0.1:0 and native `Replica` clients over WebSocket.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use doc::{
    Attr, Authority, Cell, Change, Doc, Edit, Extent, Frame, Kind, NodeId, Position, Rejected,
    Replica, To,
};
use futures_util::{SinkExt, StreamExt};
use server::{Config, Server};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub const ROOM: &str = "test-room";

pub async fn start(data: &Path) -> Server {
    start_grace(data, Duration::from_secs(60)).await
}

pub async fn start_grace(data: &Path, grace: Duration) -> Server {
    let mut config = Config::new(data.to_path_buf(), data.join("no-dist"));
    config.grace = grace;
    start_config(config).await
}

pub async fn start_config(config: Config) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    Server::start(listener, config).await.unwrap()
}

pub fn url(addr: SocketAddr, room: &str) -> String {
    format!("ws://{addr}/ws/{room}")
}

#[derive(Debug)]
pub struct Client {
    pub rep: Replica,
    ws: Option<Ws>,
    pub rejected: Vec<Rejected>,
    /// The server said the room is down to this client and gone.
    pub alone: bool,
}

/// A holder's idle socket: it sent `Listen` and holds `rep` until rung.
#[derive(Debug)]
pub struct Bell {
    pub rep: Replica,
    ws: Ws,
}

/// A replica of an empty document, as a browser holds before it shares.
pub fn local_replica() -> Replica {
    let mut room = Authority::restore(None, []).unwrap();
    let (id, step) = room.connect(Replica::hello().as_bytes()).unwrap();
    let (_, welcome) = step.send.iter().find(|(to, _)| *to == To::One(id)).unwrap();
    Replica::join(welcome.as_bytes()).unwrap()
}

/// True if a `Hello` is told the session ended and its socket is closed.
pub async fn ended(addr: SocketAddr) -> bool {
    let mut ws = open(addr, ROOM).await;
    ws.send(binary(&Replica::hello())).await.unwrap();
    let first = next_binary(&mut ws).await;
    let closed = loop {
        match ws.next().await {
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break true,
            Some(Ok(Message::Binary(_))) => break false,
            Some(Ok(_)) => {}
        }
    };
    Replica::ended(&first) && closed
}

/// A holder of an empty document invites, and a guest opens the link.
pub async fn pair(addr: SocketAddr) -> (Client, Client) {
    pair_in(addr, ROOM, local_replica()).await
}

/// A holder of `rep` invites into `room`, and a guest opens the link.
pub async fn pair_in(addr: SocketAddr, room: &str, rep: Replica) -> (Client, Client) {
    let bell = Bell::listen_in(addr, room, rep).await;
    tokio::join!(bell.answer(), Client::connect_in(addr, room))
}

impl Bell {
    pub async fn listen(addr: SocketAddr, rep: Replica) -> Bell {
        Bell::listen_in(addr, ROOM, rep).await
    }

    pub async fn listen_in(addr: SocketAddr, room: &str, rep: Replica) -> Bell {
        let mut ws = open(addr, room).await;
        ws.send(binary(&Replica::listen())).await.unwrap();
        Bell { rep, ws }
    }

    /// True if the next frame, within `wait`, is a ring.
    pub async fn rung(&mut self, wait: Duration) -> bool {
        match tokio::time::timeout(wait, next_binary(&mut self.ws)).await {
            Ok(f) => Replica::rung(&f),
            Err(_) => false,
        }
    }

    /// True if the server closes this socket within a second.
    pub async fn closed_by_server(&mut self) -> bool {
        let ended = async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(1), ended)
            .await
            .is_ok()
    }

    /// Waits for a ring, answers with a seed, and returns once welcomed. A
    /// seed that reaches a room already gone is told `Alone`; the bell then
    /// listens again, as a tab does.
    pub async fn answer(mut self) -> Client {
        loop {
            while !Replica::rung(&next_binary(&mut self.ws).await) {}
            self.offer().await;
            let reply = next_binary(&mut self.ws).await;
            if Replica::alone(&reply) {
                self.ws.send(binary(&Replica::listen())).await.unwrap();
                continue;
            }
            return self.welcomed(&reply).await;
        }
    }

    /// Sends a seed without waiting for a ring or a reply.
    pub async fn offer(&mut self) {
        self.ws.send(binary(&self.rep.seed())).await.unwrap();
    }

    /// Seeds, as after a ring, and returns once welcomed.
    pub async fn seed(mut self) -> Client {
        self.offer().await;
        let welcome = next_binary(&mut self.ws).await;
        self.welcomed(&welcome).await
    }

    async fn welcomed(mut self, welcome: &[u8]) -> Client {
        let resend = self.rep.rejoin(welcome).unwrap();
        for f in &resend {
            self.ws.send(binary(f)).await.unwrap();
        }
        Client::over(self.rep, self.ws)
    }

    /// The next frame, if one arrives within `wait`.
    pub async fn next(&mut self, wait: Duration) -> Option<Vec<u8>> {
        tokio::time::timeout(wait, next_binary(&mut self.ws))
            .await
            .ok()
    }
}

impl Client {
    fn over(rep: Replica, ws: Ws) -> Client {
        Client {
            rep,
            ws: Some(ws),
            rejected: Vec::new(),
            alone: false,
        }
    }

    pub async fn connect(addr: SocketAddr) -> Client {
        Client::connect_in(addr, ROOM).await
    }

    /// Opens a link as a guest. A hello that finds nobody listening yet is
    /// retried, so a holder's listen racing it does not matter.
    pub async fn connect_in(addr: SocketAddr, room: &str) -> Client {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut ws = open(addr, room).await;
            ws.send(binary(&Replica::hello())).await.unwrap();
            let first = next_binary(&mut ws).await;
            if !Replica::ended(&first) {
                return Client::over(Replica::join(&first).unwrap(), ws);
            }
            assert!(Instant::now() < deadline, "nobody answered the hello");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// After `Alone`: the socket listens again, holding this replica.
    pub async fn into_bell(mut self) -> Bell {
        let mut ws = self.ws.take().expect("connected");
        ws.send(binary(&Replica::listen())).await.unwrap();
        Bell { rep: self.rep, ws }
    }

    pub fn doc(&self) -> &Doc {
        self.rep.doc()
    }

    /// Applies locally without sending. `send` delivers it later.
    pub fn edit_local(&mut self, changes: Vec<Change>) -> Edit {
        self.rep.edit(changes).unwrap()
    }

    pub async fn edit(&mut self, changes: Vec<Change>) -> Edit {
        let edit = self.edit_local(changes);
        self.send(&edit.send).await;
        edit
    }

    pub async fn send(&mut self, frame: &Frame) {
        let ws = self.ws.as_mut().expect("connected");
        ws.send(binary(frame)).await.unwrap();
    }

    pub async fn send_raw(&mut self, msg: Message) {
        let ws = self.ws.as_mut().expect("connected");
        ws.send(msg).await.unwrap();
    }

    /// Drops the socket without a close handshake, as a crash would.
    pub fn drop_socket(&mut self) {
        self.ws = None;
    }

    pub async fn close(&mut self) {
        if let Some(mut ws) = self.ws.take() {
            let _ = ws.close(None).await;
            while let Some(Ok(_)) = ws.next().await {}
        }
    }

    /// Reconnects with the same identity and resends what the server has not
    /// settled.
    pub async fn rejoin(&mut self, addr: SocketAddr) {
        let mut ws = open(addr, ROOM).await;
        ws.send(binary(&self.rep.hello_again())).await.unwrap();
        let welcome = next_binary(&mut ws).await;
        let resend = self.rep.rejoin(&welcome).unwrap();
        for f in &resend {
            ws.send(binary(f)).await.unwrap();
        }
        self.ws = Some(ws);
    }

    /// Handles at most one frame that arrives within `wait`.
    async fn pump(&mut self, wait: Duration) -> bool {
        let Some(ws) = self.ws.as_mut() else {
            return false;
        };
        let Ok(msg) = tokio::time::timeout(wait, ws.next()).await else {
            return false;
        };
        match msg {
            Some(Ok(Message::Binary(b))) if Replica::alone(&b) => {
                self.alone = true;
                true
            }
            Some(Ok(Message::Binary(b))) => {
                let update = self.rep.receive(&b).unwrap();
                self.rejected.extend(update.rejected);
                true
            }
            Some(Ok(_)) => true,
            other => panic!("socket ended: {other:?}"),
        }
    }

    /// True if the server closes this socket within a second.
    pub async fn closed_by_server(&mut self) -> bool {
        let ws = self.ws.as_mut().expect("connected");
        let ended = async {
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Close(_) = msg {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(1), ended)
            .await
            .is_ok()
    }
}

/// Pumps every client until `done` holds. Panics after five seconds.
pub async fn until(clients: &mut [&mut Client], done: impl Fn(&[&mut Client]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(clients) {
        assert!(Instant::now() < deadline, "timed out waiting for clients");
        for c in clients.iter_mut() {
            while c.pump(Duration::from_millis(5)).await {}
        }
    }
}

/// Every batch settled and every view byte-identical.
pub async fn settle(clients: &mut [&mut Client]) {
    until(clients, |cs| {
        cs.iter().all(|c| c.rep.unsettled() == 0)
            && cs
                .windows(2)
                .all(|w| w[0].doc().encode() == w[1].doc().encode())
    })
    .await;
}

/// Polls `done` for up to five seconds.
pub async fn eventually(done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Changes creating a node of `kind` at the end of `parent`.
pub fn create(doc: &Doc, id: NodeId, kind: Kind, parent: NodeId, attrs: Vec<Attr>) -> Vec<Change> {
    let mut out = vec![
        Change::kind(id, kind),
        Change::place(id, doc.slot(parent, Position::Last)),
    ];
    out.extend(attrs.into_iter().map(|a| Change::set(id, a)));
    out
}

pub fn sized(x: i32, y: i32, w: u32, h: u32) -> Vec<Attr> {
    vec![
        Attr::X(Cell(x)),
        Attr::Y(Cell(y)),
        Attr::Z(Cell(0)),
        Attr::W(Extent(w)),
        Attr::H(Extent(h)),
        Attr::D(Extent(0)),
    ]
}

/// The client creates a node and waits for its ack.
pub async fn make(c: &mut Client, kind: Kind, parent: NodeId, attrs: Vec<Attr>) -> NodeId {
    let id = c.rep.new_id();
    let changes = create(c.doc(), id, kind, parent, attrs);
    c.edit(changes).await;
    until(&mut [&mut *c], |cs| cs[0].rep.unsettled() == 0).await;
    id
}

pub fn set_x(node: NodeId, x: i32) -> Vec<Change> {
    vec![Change::set(node, Attr::X(Cell(x)))]
}

async fn open(addr: SocketAddr, room: &str) -> Ws {
    connect_async(url(addr, room)).await.unwrap().0
}

fn binary(f: &Frame) -> Message {
    Message::Binary(f.as_bytes().to_vec().into())
}

async fn next_binary(ws: &mut Ws) -> Vec<u8> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(b))) => return b.to_vec(),
            Some(Ok(_)) => continue,
            other => panic!("expected a binary frame, got {other:?}"),
        }
    }
}
