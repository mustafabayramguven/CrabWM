//! Unix Domain Socket path resolution, newline-delimited JSON framing, and lightweight client helper.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;

use crate::protocol::{ClientMessage, IpcRequest, IpcResponse, ServerMessage};

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IPC server closed connection unexpectedly")]
    Disconnected,
    #[error("unexpected IPC message from server: {0}")]
    UnexpectedMessage(String),
}

/// Resolves `$XDG_RUNTIME_DIR/wm.sock` (or `/tmp/wm.sock` if `XDG_RUNTIME_DIR` is unset).
pub fn socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("WM_IPC_SOCKET") {
        if !explicit.is_empty() {
            return PathBuf::from(explicit);
        }
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !runtime_dir.is_empty() {
            return PathBuf::from(runtime_dir).join("wm.sock");
        }
    }
    PathBuf::from("/tmp/wm.sock")
}

/// Encodes a serializable message into a single newline-terminated JSON line.
pub fn encode_line<T: Serialize>(value: &T) -> Result<String, TransportError> {
    let mut s = serde_json::to_string(value)?;
    s.push('\n');
    Ok(s)
}

/// Decodes a single newline-delimited JSON line.
pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T, TransportError> {
    Ok(serde_json::from_str(line.trim())?)
}

/// Lightweight synchronous / non-blocking IPC client usable by `wm-tui` and `wm-ui`.
pub struct IpcClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

impl IpcClient {
    pub fn connect_default() -> Result<Self, TransportError> {
        Self::connect(&socket_path())
    }

    pub fn connect(path: &Path) -> Result<Self, TransportError> {
        let stream = UnixStream::connect(path)?;
        let writer = stream.try_clone()?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 1,
        })
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), TransportError> {
        self.reader.get_ref().set_nonblocking(nonblocking)?;
        self.writer.set_nonblocking(nonblocking)?;
        Ok(())
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), TransportError> {
        self.reader.get_ref().set_read_timeout(timeout)?;
        Ok(())
    }

    pub fn send_request(&mut self, request: IpcRequest) -> Result<u64, TransportError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let msg = ClientMessage::with_id(id, request);
        let line = encode_line(&msg)?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        Ok(id)
    }

    /// Sends a request and waits for the matching [`IpcResponse`], skipping any interleaved events.
    pub fn request(&mut self, request: IpcRequest) -> Result<IpcResponse, TransportError> {
        let id = self.send_request(request)?;
        loop {
            match self.read_message()? {
                ServerMessage::Response {
                    id: resp_id,
                    response,
                } if resp_id == Some(id) || resp_id.is_none() => return Ok(response),
                ServerMessage::Response { .. } => continue,
                ServerMessage::Event { .. } => continue,
            }
        }
    }

    /// Reads the next framed [`ServerMessage`]. Returns `Ok(None)` in non-blocking mode when `WouldBlock`.
    pub fn try_read_message(&mut self) -> Result<Option<ServerMessage>, TransportError> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => Err(TransportError::Disconnected),
            Ok(_) => Ok(Some(decode_line(&line)?)),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(TransportError::Io(err)),
        }
    }

    pub fn read_message(&mut self) -> Result<ServerMessage, TransportError> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(TransportError::Disconnected);
        }
        decode_line(&line)
    }

    pub fn raw_stream(&self) -> &UnixStream {
        self.reader.get_ref()
    }
}
