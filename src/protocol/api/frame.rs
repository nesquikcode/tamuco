//! Framed packet IO: postcard encoding plus plaintext and Noise-encrypted
//! frame reads and writes.

use std::io::{Read, Write};
use std::net::TcpStream;

use serde::Serialize;
use snow::TransportState;

use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::MAX_FRAME_LEN;

use super::error::{ApiError, ApiResult};

fn encode<T: Serialize>(packet: &T) -> ApiResult<Vec<u8>> {
    Ok(postcard::to_extend(packet, Vec::<u8>::new())?)
}

pub(super) fn write_plain(stream: &mut TcpStream, packet: &Client) -> ApiResult<()> {
    let frame = encode(packet)?;
    write_frame(stream, &frame)
}

pub(super) fn read_plain(stream: &mut TcpStream) -> ApiResult<Server> {
    let frame = read_frame(stream)?;
    Ok(postcard::from_bytes(&frame)?)
}

pub(super) fn write_encrypted(
    stream: &mut TcpStream,
    transport: &mut TransportState,
    packet: &Client,
) -> ApiResult<()> {
    let plaintext = encode(packet)?;

    if plaintext.len() + 16 > MAX_FRAME_LEN {
        return Err(ApiError::FrameTooLarge);
    }

    let mut ciphertext = vec![0u8; plaintext.len() + 16];
    let len = transport.write_message(&plaintext, &mut ciphertext)?;
    write_frame(stream, &ciphertext[..len])
}

pub(super) fn read_encrypted(
    stream: &mut TcpStream,
    transport: &mut TransportState,
) -> ApiResult<Server> {
    let ciphertext = read_frame(stream)?;
    let mut plaintext = vec![0u8; MAX_FRAME_LEN];
    let len = transport.read_message(&ciphertext, &mut plaintext)?;
    Ok(postcard::from_bytes(&plaintext[..len])?)
}

pub(super) fn read_frame<R: Read>(reader: &mut R) -> ApiResult<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;

    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(ApiError::InvalidFrame(len));
    }

    let mut frame = vec![0u8; len];
    reader.read_exact(&mut frame)?;
    Ok(frame)
}

pub(super) fn write_frame<W: Write>(writer: &mut W, frame: &[u8]) -> ApiResult<()> {
    let len = u32::try_from(frame.len()).map_err(|_| ApiError::FrameTooLarge)?;

    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(frame)?;
    writer.flush()?;
    Ok(())
}
