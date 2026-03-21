use anyhow::Result;
use rustls::ServerConfig;
use serde_json;

use std::fs::{read, write};

mod transport;
mod protocol;
mod utils;

use crate::transport::server::{MUCOServer, MUCOConfig};
use crate::utils::logger::Logger;

#[tokio::main]
async fn main() -> Result<()> {
    let logger = Logger::new(None, Some(0));
    logger.info("Starting MUCO server...");

    let config = match read("muco-config.json") { Ok(v) => serde_json::from_slice(&v).unwrap(), Err(_) => {MUCOConfig { addr: "127.0.0.1:3232".to_string(), certs: None }} };
    write("muco-config.json", serde_json::to_string_pretty(&config).unwrap());
    let mut server = MUCOServer::init(config);
    server.run().await?;

    Ok(())
}