use crate::transport::transport::{DynTransport, UdpConn};
use rustls::ServerConfig;
use tokio::net::{TcpListener, UdpSocket};
use tokio::task;
use tokio::signal;
use tokio::select;
use anyhow::Result;
use uuid::Uuid;
use std::fs;
use std::net::SocketAddr;
use serde_json;
use serde::{Serialize, Deserialize};
use std::sync::Arc;
use std::vec;
use std::collections::HashMap;
use tokio::sync::Mutex;
use crate::protocol::packets::{Packet, Chunk, PacketChunk};
use crate::protocol::protocol::{Chat, Client, FileDataStatus, Message, UserMessage, Proto};
use crate::utils::logger::Logger;
use bincode::{serialize, deserialize};

pub async fn accessed(id: &Uuid, state: &Arc<Mutex<ServerState>>) -> bool {
    state.lock().await.clone().clients.contains_key(id)
}

pub async fn handle_connection(mut transport: DynTransport, config: MUCOConfig, state: Arc<Mutex<ServerState>>) -> Result<()> {
    let logger = Logger::new(None, Some(0));

    let mut buf = [0u8; 2048];
    let mut packet_seqnum: u64 = 0;
    let mut userid: Option<Uuid> = None;

    loop {
        let n = transport.recv(&mut buf).await?;
        let mut chunk_seqnum: u64 = 0;
        if n == 0 {
            continue;
        }

        let packet: Packet = match deserialize::<Packet>(&buf[..n]) {
            Ok(p) => {
                match userid {
                    Some(value) => {}
                    None => {
                        logger.dbg(&format!("Registered new client: {}.", p.userid.to_string()));
                        userid = Some(p.userid);
                    }
                };
                p
            },
            Err(e) => {
                logger.err(&format!("Failed to deserealize packet: {}", e));
                continue;
            }
        };
        let packetid = Uuid::new_v4();
        let mut respdone  = false;
        let mut afterbuild: Vec<AfterBuildActions> = vec![];
        let mut resp = Packet { packetseq: packet_seqnum, packetid: packetid, userid: match userid {Some(x) => x, None => packet.userid}, chunks: vec![] };
        for chunk in packet.chunks {
            if !respdone {
                match chunk.data {
                    Chunk::Ping { randflag, text } => {
                        resp.chunks.push(
                            PacketChunk
                            {
                                sequence_num: chunk_seqnum,
                                data: Chunk::Ping { randflag, text: "Pong! >w<\nTaMUCO Server v.1.0.0 (rustc)".to_string() }
                            }
                        );
                        chunk_seqnum += 1;
                    }
                    Chunk::ConnRequest { nickname } => {
                        let clients = {
                            let state = state.lock().await;
                            state.clients.clone()
                        };
                        for (id, client) in clients {
                            if packet.userid == id {
                                logger.dbg("Got client match on ConnRequest, rejected.");
                                afterbuild.push(AfterBuildActions::THROWCONN);

                                resp.chunks.push(
                                    PacketChunk { sequence_num: chunk_seqnum, data: Chunk::ConnReject { reason: "already connected to server".to_string() }}
                                );
                                respdone = true;
                                break;
                            }
                        }
                        if respdone {break;}

                        let mut allowedchats = vec![];
                        let chats = {
                            let state = state.lock().await;
                            state.chats.clone()
                        };

                        for (id, chat) in chats {
                            if chat.users.contains(&packet.userid) || chat.admins.contains(&packet.userid) {
                                allowedchats.push(chat);
                            }
                        }
                        
                        state.lock().await.newclient(transport.getadddr().await?, transport.getproto().await?, packet.userid, nickname);
                        resp.chunks.push(
                            PacketChunk { sequence_num: chunk_seqnum, data: Chunk::ConnAccept { history: allowedchats } }
                        );

                        chunk_seqnum += 1;
                    }
                    Chunk::ConnReject { reason } => {} // ConnReject is a server-side chunk
                    Chunk::ConnAccept { history } => {} // ConnAccept is a server-side chunk
                    Chunk::ConnClose { reason } => {
                        if !accessed(&packet.userid, &state).await {continue;}
                        logger.info(&format!("Client {} closed connection with reason: {}.", userid.unwrap().to_string(), reason));
                        state.lock().await.delclient(&packet.userid);
                        transport.closesock().await?;
                        return Ok(());
                    }
                    Chunk::NewChat { name, description, avatarurl, allowed } => {
                        if !accessed(&packet.userid, &state).await {continue;}
                        let mut users = allowed.clone();
                        if users.contains(&packet.userid) {users.retain(|c| *c == packet.userid);}
                        let chat = Chat {
                            id: Uuid::new_v4(),
                            users: users,
                            admins: vec![packet.userid],
                            messages: Vec::new(),
                            name: name,
                            description: match description {Some(v) => v, None => "".to_string()},
                            avatarurl: match avatarurl {Some(v) => v, None => "".to_string()}
                        };
                        state.lock().await.chats.insert(chat.id, chat.clone());
                        logger.dbg(&format!("Created chat {}.", chat.id));
                        resp.chunks.push(
                            PacketChunk {
                                sequence_num: chunk_seqnum,
                                data: Chunk::ChatData {
                                    name: chat.name,
                                    description: Some(chat.description),
                                    avatarurl: Some(chat.avatarurl),
                                    id: chat.id
                                }
                            }
                        );
                        chunk_seqnum += 1;
                    }
                    Chunk::DelChat { id } => {
                        if !accessed(&packet.userid, &state).await {continue;}
                        let s = state.lock().await.clone();
                        let chat = s.chats.get(&id);
                        match chat {
                            Some(v) => {
                                resp.chunks.push(
                                    PacketChunk {
                                        sequence_num: chunk_seqnum,
                                        data: Chunk::DelChat { id }
                                    }
                                );
                                state.lock().await.chats.remove(&id);
                                logger.dbg(&format!("Deleted chat {}.", id));
                            }
                            None => {
                                resp.chunks.push(
                                    PacketChunk {
                                        sequence_num: chunk_seqnum,
                                        data: Chunk::NotFoundError { reason: "unknown chat".to_string() }
                                    }
                                );
                            }
                        }
                    }
                    Chunk::ChangeChat { id, name, description, avatarurl, allowed } => {
                        if !accessed(&packet.userid, &state).await {continue;}
                        let s = state.lock().await.clone();
                        let chat = s.chats.get(&id);
                        match chat {
                            Some(v) => {
                                let data = chat.unwrap().clone();
                                let chat = Chat {
                                    id: data.id,
                                    users: match allowed {Some(v) => v, None => data.users},
                                    admins: data.admins,
                                    messages: data.messages,
                                    name: match name {Some(v) => v, None => data.name},
                                    description: match description {Some(v) => v, None => data.description},
                                    avatarurl: match avatarurl {Some(v) => v, None => data.avatarurl}
                                };
                                state.lock().await.chats.remove(&chat.id).insert(chat.clone());
                                resp.chunks.push(
                                    PacketChunk {
                                        sequence_num: chunk_seqnum,
                                        data: Chunk::ChatData {
                                            name: chat.name,
                                            description: Some(chat.description),
                                            avatarurl: Some(chat.avatarurl),
                                            id: chat.id
                                        }
                                    }
                                );
                                chunk_seqnum += 1;
                            }
                            None => {
                                resp.chunks.push(
                                    PacketChunk {
                                        sequence_num: chunk_seqnum,
                                        data: Chunk::NotFoundError{ reason: "unknown chat".to_string() }
                                    }
                                );
                            }
                        }
                    }
                    Chunk::FetchChats {  } => {
                        if !accessed(&packet.userid, &state).await {continue;}
                        let allchats = state.lock().await.chats.clone();
                        for (id, chat) in allchats {
                            if chat.users.contains(&packet.userid) || chat.admins.contains(&packet.userid) {
                                resp.chunks.push(
                                    PacketChunk {
                                        sequence_num: chunk_seqnum,
                                        data: Chunk::ChatData {
                                            name: chat.name,
                                            description: Some(chat.description),
                                            avatarurl: Some(chat.avatarurl),
                                            id: chat.id
                                        }
                                    }
                                );
                                chunk_seqnum += 1;
                            }
                        }
                    }
                    Chunk::Message { value, timestamp, chat } => {
                        let msg = Message {
                            chat: chat,
                            message: value,
                            author: state.lock().await.clients.get(&packet.userid).unwrap().nickname.clone(),
                            timestamp: timestamp,
                            sequence_num: state.lock().await.chats.get(&chat).unwrap().messages.last().unwrap().msg.sequence_num + 1,
                            message_id: Uuid::new_v4()
                        };
                        let usermsg = UserMessage {
                            msg: msg,
                            abstractid: *state.lock().await.rtoabsid.get(&packet.userid).unwrap()
                        };
                        let chatobj = state.lock().await.chats.get(&chat).unwrap().clone();
                        state.lock().await.chats.entry(chat).and_modify(|c| c.messages.push(usermsg.clone()));
                        resp.chunks.push(
                            PacketChunk {
                                sequence_num: chunk_seqnum,
                                data: Chunk::ChatMessage { msg: usermsg, chat: chatobj }
                            }
                        );
                        chunk_seqnum += 1;
                    }
                    _ => todo!()
                }
            } else {break;}
        }
        transport.send(&match serialize(&resp) {Ok(v) => v, Err(_) => continue}).await?;
        packet_seqnum += 1;
        for action in afterbuild {
            match action {
                AfterBuildActions::CONTINUE => {},
                AfterBuildActions::THROWCONN => {
                    transport.closesock().await?;
                    return Ok(());
                }
            }
        }
    }
}

pub async fn run_tcp(config: MUCOConfig, state: Arc<Mutex<ServerState>>, listener: Arc<TcpListener>) -> Result<()> {
    let logger = Logger::new(None, Some(0));
    logger.info(&format!("TCP thread started on {}.", config.addr));
    loop {
        let (socket, addr) = listener.accept().await?;
        logger.dbg(&format!("TCP socket connected: {}.", addr));

        let transport: DynTransport = Box::new(socket);
        tokio::spawn(handle_connection(transport, config.clone(), state.clone()));
    }
}

pub async fn run_udp(config: MUCOConfig, state: Arc<Mutex<ServerState>>, listener: Arc<UdpSocket>) -> Result<()> {
    let logger = Logger::new(None, Some(0));
    logger.info(&format!("UDP thread started on {}.", config.addr));
    loop {
        let mut buf = [0u8; 2048];
        let (n, peer) = listener.recv_from(&mut buf).await?;
        logger.dbg(&format!("Received UDP packet."));

        let udp_conn = UdpConn::new(listener.clone(), peer);
        let transport: DynTransport = Box::new(udp_conn);

        tokio::spawn(handle_connection(transport, config.clone(), state.clone()));
    }
}

pub enum AfterBuildActions {
    THROWCONN,
    CONTINUE
}

#[derive(Serialize, Deserialize, Clone)]
pub struct MUCOConfig {
    pub addr: String,
    pub certs: Option<Vec<String>>
}

#[derive(Clone)]
pub struct ServerState {
    pub chats: HashMap<Uuid, Chat>,
    pub clients: HashMap<Uuid, Client>,
    pub rtoabsid: HashMap<Uuid, Uuid>, // RealID      :  AbstractID
    pub abstorid: HashMap<Uuid, Uuid> //  AbstractID  :  RealID
}

impl ServerState {
    fn newclient(&mut self, addres: SocketAddr, proto: Proto, userid: Uuid, nickname: String) -> (Uuid, Uuid) {
        let client = Client {
            addres: addres,
            proto: proto,
            userid: userid,
            abstractid: Uuid::new_v4(),
            nickname: nickname
        };
        let absid = client.abstractid.clone();
        let userid = client.userid.clone();
        self.clients.insert(client.userid, client);
        self.rtoabsid.insert(userid, absid);
        self.abstorid.insert(absid, userid);
        return (absid, userid);
    }

    fn delclient(&mut self, userid: &Uuid) {
        let absid = *self.rtoabsid.get(userid).unwrap();
        self.rtoabsid.remove(userid);
        self.abstorid.remove(&absid);
        self.clients.remove(userid);
    }
}

pub struct MUCOServer {
    pub config: MUCOConfig,
    tcp_listener: Option<Arc<TcpListener>>,
    udp_listener: Option<Arc<UdpSocket>>
}

impl MUCOServer {
    pub fn init(config: MUCOConfig) -> MUCOServer {
        Self { config: config, tcp_listener: None, udp_listener: None }
    }

    pub async fn run(&mut self) -> Result<()> {
        self.tcp_listener = Some(Arc::new(TcpListener::bind(&self.config.addr).await?));
        self.udp_listener = Some(Arc::new(UdpSocket::bind(&self.config.addr).await?));

        let udpl = self.udp_listener.as_ref().unwrap().clone();
        let tcpl = self.tcp_listener.as_ref().unwrap().clone();

        let udpconf = self.config.clone();
        let tcpconf = self.config.clone();

        let chats = match fs::read("chats.json") {Ok(v) => serde_json::from_str(&String::from_utf8_lossy(&v))?, Err(_) => HashMap::new() };

        let state = Arc::new(Mutex::new(ServerState { chats: chats, clients: HashMap::<Uuid, Client>::new(), rtoabsid: HashMap::new(), abstorid: HashMap::new() }));

        let udptask = task::spawn(run_udp(udpconf, state.clone(), udpl));
        let tcptask = task::spawn(run_tcp(tcpconf, state.clone(), tcpl));

        select! {
            res = async { tokio::try_join!(udptask, tcptask) } => {
                res?;
            }
            _ = signal::ctrl_c() => {
                let logger = Logger::new(None, None);
                logger.info("Shutting down server...");
                let state_guard = state.lock().await;
                let chats_serializable = state_guard.chats.clone();
                let json = serde_json::to_string_pretty(&chats_serializable)?;
                tokio::fs::write("chats.json", json).await?;
                logger.info("Bye!");
            }
        }

        Ok(())
    }
}