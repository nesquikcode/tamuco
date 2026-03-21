use std::net::SocketAddr;

use serde::{Serialize, Deserialize};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone)]
pub enum Proto {
    TCP,
    UDP
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Message {
    pub chat: Uuid,
    pub message: String,
    pub author: String,
    pub timestamp: u64,
    pub sequence_num: u64,
    pub message_id: Uuid
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UserMessage {
    pub msg: Message,
    pub abstractid: Uuid
}

#[derive(Serialize, Deserialize)]
pub enum FileDataStatus {
    FETCHINGMETA,
    UPLOADING,
    DOWNLOADING,
    DONE
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Chat {
    pub id: Uuid,
    pub users: Vec<Uuid>,
    pub admins: Vec<Uuid>,
    pub messages: Vec<UserMessage>,
    pub name: String,
    pub description: String,
    pub avatarurl: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Client {
    pub addres: SocketAddr,
    pub proto: Proto,
    pub userid: Uuid,
    pub abstractid: Uuid,
    pub nickname: String
}