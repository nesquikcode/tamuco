use tokio::net::TcpStream;
use tokio::io::{AsyncWriteExt, AsyncReadExt};
use uuid::Uuid;
use tamuco_server::protocol::packets::{self, Packet, PacketChunk};
use tamuco_server::utils::logger::Logger;

#[tokio::main]
async fn main() {
    let logger = Logger::new(None, Some(0));
    let addr = "127.0.0.1:3232";
    let socket = TcpStream::connect(addr).await;
    match socket {
        Ok(mut socket) => {
            logger.info(&format!("+ Connected to server ({}).", addr));
            let userid = match Uuid::parse_str("dc086b92fefe4b76a4325f17a875f5ae") {
                Ok(val) => val,
                Err(_) => Uuid::new_v4()
            };
            logger.info(&format!("+ Generated client uuid: {}.", userid.to_string()));
            let ping = packets::Packet {
                packetseq: 0,
                packetid: Uuid::new_v4(),
                userid: userid,
                chunks: vec![
                    packets::PacketChunk {
                        sequence_num: 0,
                        data: packets::Chunk::ConnRequest { nickname: "ыаыаыаыа".to_string() }
                    },
                    /*packets::PacketChunk {
                        sequence_num: 1,
                        data: packets::Chunk::NewChat { name: "ssddsf".to_string(), description: None, avatarurl: None, allowed: vec![] }
                    },*/
                    packets::PacketChunk {
                        sequence_num: 2,
                        data: packets::Chunk::Message { value: "ыыы аааа аыаыа ыыы".to_string(), timestamp: 0, chat: match Uuid::parse_str("8e19baebdbf3418f88c0cf56158d0ed6") {Ok(val) => val,Err(_) => Uuid::new_v4()}}
                    },
                    PacketChunk {
                        sequence_num: 3,
                        data: packets::Chunk::FetchChats {  }
                    }
                ],
            };
            let packed = bincode::serialize(&ping);
            match packed {
                Ok(packed) => {
                    let _ = socket.write(&packed).await;
                }
                Err(_) => {
                    logger.err("Failed to serialize packet.");
                }
            }

            let mut buf = [0u8; 2048];
            match socket.read(&mut buf).await {
                Ok(n) if n > 0 => {
                    let packet = bincode::deserialize(&mut buf[..n]);
                    match packet {
                        Ok(packet) => {
                            let packets::Packet { packetseq, packetid, userid, chunks } = packet;
                            for chunk in chunks {
                                match chunk.data {
                                    packets::Chunk::Ping { randflag, text } => {
                                        logger.info(&format!(":: Processed PING chunk from userid={}, pid={}, pseq={}, chunk_seqnum={}, randflag={}, text={}", userid, packetid, packetseq, chunk.sequence_num, randflag, text));
                                    },
                                    packets::Chunk::ConnReject { reason } => {
                                        logger.info(&format!(":: Processed CONNREJECT chunk from userid={}, pid={}, pseq={}, chunk_seqnum={}, reason={}", userid, packetid, packetseq, chunk.sequence_num, reason));
                                    }
                                    packets::Chunk::ConnAccept { history } => {
                                        logger.info(&format!(":: Processed CONNACCEPT chunk from userid={}, pid={}, pseq={}, chunk_seqnum={}, history={:?}", userid, packetid, packetseq, chunk.sequence_num, history));
                                    },
                                    packets::Chunk::ChatData { name, description, avatarurl, id } => {
                                        logger.info(&format!(":: Processed CHATDATA chunk from userid={}, pid={}, pseq={}, chunk_seqnum={}, name={}, description={}, avatarurl={}, id={}", userid, packetid, packetseq, chunk.sequence_num, name, description.unwrap(), avatarurl.unwrap(), id))
                                    }
                                    _ => todo!()
                                }
                            }
                        }
                        Err(_) => {
                            logger.err("Failed to deserialize packet.");
                        }
                    }
                }
                _ => {
                    logger.err("Failed to read from socket.");
                }
            }
            let resp = Packet {
                packetid: Uuid::new_v4(),
                packetseq: 0,
                userid: userid,
                chunks: vec![
                    PacketChunk {
                        sequence_num: 1,
                        data: packets::Chunk::ConnClose { reason: "bye!".to_string() }
                    }
                ]
            };
            socket.write(&bincode::serialize(&resp).unwrap()).await.unwrap();
            socket.shutdown().await.unwrap();
            logger.info("Test success!");
            loop {}
        }
        Err(_) => {
            logger.err("- Connection failed.");
        }
    }
}