use tokio::net::{TcpStream, UdpSocket};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use async_trait::async_trait;
use anyhow::Result;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::protocol::protocol::{Proto};

#[async_trait]
pub trait Transport: Send + Sync {
    async fn send(&mut self, data: &[u8]) -> Result<()>;
    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize>;
    async fn closesock(&mut self) -> Result<()>;
    async fn getadddr(&mut self) -> Result<SocketAddr>;
    async fn getproto(&mut self) -> Result<Proto>;
}

#[async_trait]
impl Transport for TcpStream {
    async fn send(&mut self, data: &[u8]) -> Result<()> {
        self.write_all(data).await?;
        Ok(())
    }

    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize> {
        let n = self.read(buf).await?;
        Ok(n)
    }


    async fn closesock(&mut self) -> Result<()> {
        self.shutdown().await?;
        Ok(())
    }

    async fn getadddr(&mut self) -> Result<SocketAddr> {
        Ok(self.peer_addr()?)
    }

    async fn getproto(&mut self) -> Result<Proto> {
        Ok(Proto::TCP)
    }
}

pub struct UdpConn {
    socket: Arc<UdpSocket>,
    peer: SocketAddr,
}

impl UdpConn {
    pub fn new(socket: Arc<UdpSocket>, peer: SocketAddr) -> Self {
        Self { socket, peer }
    }
}

#[async_trait]
impl Transport for UdpConn {
    async fn send(&mut self, data: &[u8]) -> Result<()> {
        self.socket.send_to(data, &self.peer).await?;
        Ok(())
    }

    async fn recv(&mut self, buf: &mut [u8]) -> Result<usize> {
        let (n, addr) = self.socket.recv_from(buf).await?;
        self.peer = addr;
        Ok(n)
    }

    async fn closesock(&mut self) -> Result<()> {
        Ok(())
    }

    async fn getadddr(&mut self) -> Result<SocketAddr> {
        Ok(self.peer)
    }

    async fn getproto(&mut self) -> Result<Proto> {
        Ok(Proto::UDP)
    }
}

pub type DynTransport = Box<dyn Transport>;