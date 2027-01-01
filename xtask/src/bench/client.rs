//! The few `termothd` IPC messages the benchmark needs, written with `std` only so `xtask` does not
//! depend on the product crates. The layout mirrors `termoth-protocol`: a 5-byte frame header, a
//! 16-byte envelope header and a `postcard` body. Protocol changes within one major version are
//! additive, so the variant numbers below stay valid.

use std::error::Error;
use std::io::{Read, Write};

const MAGIC: &[u8; 4] = b"TMTH";
const PROTOCOL_MAJOR: u16 = 1;
const PROTOCOL_MINOR: u16 = 3;
const ENVELOPE_HEADER_LEN: usize = 16;
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

const LANE_CONTROL: u8 = 0;
const LANE_RENDER: u8 = 1;

const CLIENT_SPAWN_PANE: u64 = 0;
const CLIENT_ATTACH_PANE: u64 = 1;
const CLIENT_INPUT_BYTES: u64 = 5;
const CLIENT_FRAME_ACK: u64 = 7;
const CLIENT_SHUTDOWN: u64 = 11;
const CLIENT_LIST_PANE_PIDS: u64 = 15;

const DAEMON_PANE_SPAWNED: u64 = 0;
const DAEMON_PANE_ATTACHED: u64 = 1;
const DAEMON_RENDER_DELTA: u64 = 4;
const DAEMON_ERROR: u64 = 9;
const DAEMON_PANE_PIDS: u64 = 15;

const COLS: u64 = 80;
const ROWS: u64 = 24;

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Stream = std::fs::File;

#[cfg(unix)]
fn open(endpoint: &str) -> std::io::Result<Stream> {
    Stream::connect(endpoint)
}

/// A synchronous pipe handle is enough: the benchmark reads and writes from one thread only.
#[cfg(windows)]
fn open(endpoint: &str) -> std::io::Result<Stream> {
    use std::os::windows::fs::OpenOptionsExt as _;

    // Keeps a foreign pipe server from impersonating this process.
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(format!(r"\\.\pipe\{endpoint}"))
}

fn put_uint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_uint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_size(out: &mut Vec<u8>) {
    // Columns, rows and an unknown pixel size.
    for value in [COLS, ROWS, 0, 0] {
        put_uint(out, value);
    }
}

/// Cursor over one received `postcard` body.
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn uint(&mut self) -> Result<u64, Box<dyn Error>> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.0.split_first().ok_or("truncated daemon reply")?;
            self.0 = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err("malformed integer in daemon reply".into())
    }

    fn bytes(&mut self) -> Result<&'a [u8], Box<dyn Error>> {
        let len = usize::try_from(self.uint()?)?;
        let (head, rest) = self
            .0
            .split_at_checked(len)
            .ok_or("truncated daemon reply")?;
        self.0 = rest;
        Ok(head)
    }
}

struct Frame {
    req_id: u64,
    body: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct Client {
    stream: Stream,
    next_req_id: u64,
}

impl Client {
    pub(super) fn connect(endpoint: &str) -> std::io::Result<Self> {
        Ok(Self {
            stream: open(endpoint)?,
            next_req_id: 1,
        })
    }

    fn send(&mut self, lane: u8, req_id: u64, body: &[u8]) -> Result<(), Box<dyn Error>> {
        let len = u32::try_from(ENVELOPE_HEADER_LEN + body.len())?;
        let mut frame = Vec::with_capacity(5 + ENVELOPE_HEADER_LEN + body.len());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.push(lane);
        frame.extend_from_slice(MAGIC);
        frame.extend_from_slice(&PROTOCOL_MAJOR.to_le_bytes());
        frame.extend_from_slice(&PROTOCOL_MINOR.to_le_bytes());
        frame.extend_from_slice(&req_id.to_le_bytes());
        frame.extend_from_slice(body);
        self.stream
            .write_all(&frame)
            .map_err(|err| format!("lost the daemon connection ({:?})", err.kind()))?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Frame, Box<dyn Error>> {
        let lost = |err: std::io::Error| {
            format!("lost the daemon connection or timed out ({:?})", err.kind())
        };
        let mut header = [0_u8; 5];
        self.stream.read_exact(&mut header).map_err(lost)?;
        let [a, b, c, d, _lane] = header;
        let len = usize::try_from(u32::from_le_bytes([a, b, c, d]))?;
        if !(ENVELOPE_HEADER_LEN..=MAX_FRAME_BYTES).contains(&len) {
            return Err("daemon sent a frame of impossible length".into());
        }
        let mut payload = vec![0_u8; len];
        self.stream.read_exact(&mut payload).map_err(lost)?;
        let body = payload.split_off(ENVELOPE_HEADER_LEN);
        let req_id = payload
            .strip_prefix(MAGIC)
            .and_then(|rest| rest.get(4..))
            .and_then(|rest| <[u8; 8]>::try_from(rest).ok())
            .map(u64::from_le_bytes)
            .ok_or("daemon sent an invalid envelope")?;
        Ok(Frame { req_id, body })
    }

    /// Reads one frame, acknowledging render deltas so the daemon keeps sending them. Returns the
    /// request id, the message variant and the cursor column of a delta.
    fn next(&mut self) -> Result<(u64, Frame, Option<u64>), Box<dyn Error>> {
        let frame = self.receive()?;
        let mut body = Body(&frame.body);
        let variant = body.uint()?;
        let mut cursor_col = None;
        if variant == DAEMON_ERROR {
            let code = String::from_utf8_lossy(body.bytes()?);
            let code: String = code
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            return Err(format!("daemon returned error code `{code}`").into());
        }
        if variant == DAEMON_RENDER_DELTA {
            let pane_id = body.uint()?;
            let seq = body.uint()?;
            for _ in 0..body.uint()? {
                body.uint()?;
            }
            body.bytes()?;
            cursor_col = Some(body.uint()?);
            let mut ack = Vec::new();
            put_uint(&mut ack, CLIENT_FRAME_ACK);
            put_uint(&mut ack, pane_id);
            put_uint(&mut ack, seq);
            self.send(LANE_RENDER, 0, &ack)?;
        }
        Ok((variant, frame, cursor_col))
    }

    /// Sends a request and returns the body of its reply, after the variant number.
    fn request(&mut self, body: &[u8], expected: u64) -> Result<Vec<u8>, Box<dyn Error>> {
        let req_id = self.next_req_id;
        self.next_req_id += 1;
        self.send(LANE_CONTROL, req_id, body)?;
        loop {
            let (variant, frame, _) = self.next()?;
            if frame.req_id != req_id {
                continue;
            }
            if variant != expected {
                return Err(format!("unexpected daemon reply (variant {variant})").into());
            }
            let mut body = Body(&frame.body);
            body.uint()?;
            return Ok(body.0.to_vec());
        }
    }

    /// Process id reported by the daemon on the other end.
    pub(super) fn daemon_pid(&mut self) -> Result<u64, Box<dyn Error>> {
        let mut body = Vec::new();
        put_uint(&mut body, CLIENT_LIST_PANE_PIDS);
        Body(&self.request(&body, DAEMON_PANE_PIDS)?).uint()
    }

    pub(super) fn spawn_pane(
        &mut self,
        program: &str,
        args: &[&str],
        cwd: &str,
    ) -> Result<u64, Box<dyn Error>> {
        let mut body = Vec::new();
        put_uint(&mut body, CLIENT_SPAWN_PANE);
        for value in [cwd, program] {
            body.push(1);
            put_bytes(&mut body, value.as_bytes());
        }
        put_uint(&mut body, args.len() as u64);
        for arg in args {
            put_bytes(&mut body, arg.as_bytes());
        }
        put_uint(&mut body, 0); // No extra environment.
        put_size(&mut body);
        Body(&self.request(&body, DAEMON_PANE_SPAWNED)?).uint()
    }

    pub(super) fn attach(&mut self, pane_id: u64) -> Result<(), Box<dyn Error>> {
        let mut body = Vec::new();
        put_uint(&mut body, CLIENT_ATTACH_PANE);
        put_uint(&mut body, pane_id);
        put_size(&mut body);
        self.request(&body, DAEMON_PANE_ATTACHED)?;
        Ok(())
    }

    pub(super) fn input(&mut self, pane_id: u64, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
        let mut body = Vec::new();
        put_uint(&mut body, CLIENT_INPUT_BYTES);
        put_uint(&mut body, pane_id);
        put_bytes(&mut body, bytes);
        self.send(LANE_CONTROL, 0, &body)
    }

    /// Blocks until a render delta puts the cursor on `column`. Only one pane may be producing
    /// output at a time.
    pub(super) fn wait_for_cursor(&mut self, column: u64) -> Result<(), Box<dyn Error>> {
        while self.next()?.2 != Some(column) {}
        Ok(())
    }

    pub(super) fn shutdown(&mut self) -> Result<(), Box<dyn Error>> {
        let mut body = Vec::new();
        put_uint(&mut body, CLIENT_SHUTDOWN);
        self.send(LANE_CONTROL, 0, &body)
    }
}
