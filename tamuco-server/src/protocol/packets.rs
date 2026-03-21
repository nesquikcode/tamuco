use serde::{Serialize, Deserialize};
use uuid::Uuid;

use crate::protocol::protocol::{Chat, FileDataStatus, Message, UserMessage};

#[derive(Serialize, Deserialize)]
pub enum Chunk {
    Ping { randflag: u8, text: String },
    ConnRequest{ nickname: String },
    ConnAccept { history: Vec<Chat> },
    ConnReject { reason: String },
    ConnClose { reason: String },
    ChangeNickname { value: String },
    ChangeMessage { seqnum: u64, value: String },
    ChangeUserID { value: String },
    Message { value: String, timestamp: u64, chat: Uuid },
    ChatMessage { msg: UserMessage, chat: Chat },
    FileData { status: FileDataStatus, chunkseq: u64, value: Option<u64>},
    ChatData { name: String, description: Option<String>, avatarurl: Option<String>, id: Uuid},
    FetchChats {},
    NewChat { name: String, description: Option<String>, avatarurl: Option<String>, allowed: Vec<Uuid> },
    DelChat { id: Uuid },
    NotFoundError { reason: String },
    ChangeChat { id: Uuid, name: Option<String>, description: Option<String>, avatarurl: Option<String>, allowed: Option<Vec<Uuid>>}
}

#[derive(Serialize, Deserialize)]
pub struct PacketChunk {
    pub sequence_num: u64,
    pub data: Chunk,
}

#[derive(Serialize, Deserialize)]
pub struct Packet {
    pub packetseq: u64,
    pub packetid: Uuid,
    pub userid: Uuid,
    pub chunks: Vec<PacketChunk>
}