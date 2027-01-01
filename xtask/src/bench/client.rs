//! The few `termothd` IPC requests the benchmark needs, framed by `termoth-protocol`.

use std::error::Error;
use std::io::{Read, Write};

use termoth_protocol::{
    ClientMessage, DaemonMessage, Envelope, FRAME_HEADER_LEN, FrameHeader, PaneId,
    SpawnPaneRequest, TerminalSize, decode_payload, encode_frame,
};

const SIZE: TerminalSize = TerminalSize {
    cols: 80,
    rows: 24,
    pixel_width: 0,
    pixel_height: 0,
};

const UNEXPECTED_REPLY: &str = "unexpected daemon reply";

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

    fn send(&mut self, req_id: u64, message: ClientMessage) -> Result<(), Box<dyn Error>> {
        let frame = encode_frame(message.default_lane(), &Envelope::new(req_id, message))?;
        self.stream
            .write_all(&frame)
            .map_err(|err| format!("lost the daemon connection ({:?})", err.kind()))?;
        Ok(())
    }

    fn receive(&mut self) -> Result<Envelope<DaemonMessage>, Box<dyn Error>> {
        let lost = |err: std::io::Error| {
            format!("lost the daemon connection or timed out ({:?})", err.kind())
        };
        let mut header = [0_u8; FRAME_HEADER_LEN];
        self.stream.read_exact(&mut header).map_err(lost)?;
        // Rejects an oversized length before anything is allocated for it.
        let header =
            FrameHeader::decode(header).map_err(|_| "daemon sent an invalid frame header")?;
        let mut payload = vec![0_u8; usize::try_from(header.payload_len)?];
        self.stream.read_exact(&mut payload).map_err(lost)?;
        Ok(decode_payload(header, &payload).map_err(|_| "daemon sent an invalid message")?)
    }

    /// Reads one message, acknowledging render deltas so the daemon keeps sending them.
    fn next(&mut self) -> Result<Envelope<DaemonMessage>, Box<dyn Error>> {
        let reply = self.receive()?;
        match &reply.payload {
            DaemonMessage::Error { code, .. } => {
                let code: String = code
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                return Err(format!("daemon returned error code `{code}`").into());
            }
            DaemonMessage::RenderDelta(delta) => {
                let ack = ClientMessage::FrameAck {
                    pane_id: delta.pane_id,
                    seq: delta.seq,
                };
                self.send(0, ack)?;
            }
            _ => {}
        }
        Ok(reply)
    }

    /// Sends a request and returns its reply.
    fn request(&mut self, message: ClientMessage) -> Result<DaemonMessage, Box<dyn Error>> {
        let req_id = self.next_req_id;
        self.next_req_id += 1;
        self.send(req_id, message)?;
        loop {
            let reply = self.next()?;
            if reply.req_id == req_id {
                return Ok(reply.payload);
            }
        }
    }

    /// Process id reported by the daemon on the other end.
    pub(super) fn daemon_pid(&mut self) -> Result<u32, Box<dyn Error>> {
        match self.request(ClientMessage::ListPanePids)? {
            DaemonMessage::PanePids { daemon_pid, .. } => Ok(daemon_pid),
            _ => Err(UNEXPECTED_REPLY.into()),
        }
    }

    pub(super) fn spawn_pane(
        &mut self,
        program: &str,
        args: &[&str],
        cwd: &str,
    ) -> Result<PaneId, Box<dyn Error>> {
        let request = SpawnPaneRequest {
            cwd: Some(cwd.to_owned()),
            shell: Some(program.to_owned()),
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            env: Vec::new(),
            size: SIZE,
        };
        match self.request(ClientMessage::SpawnPane(request))? {
            DaemonMessage::PaneSpawned { pane_id } => Ok(pane_id),
            _ => Err(UNEXPECTED_REPLY.into()),
        }
    }

    pub(super) fn attach(&mut self, pane_id: PaneId) -> Result<(), Box<dyn Error>> {
        let attach = ClientMessage::AttachPane {
            pane_id,
            size: SIZE,
        };
        match self.request(attach)? {
            DaemonMessage::PaneAttached { .. } => Ok(()),
            _ => Err(UNEXPECTED_REPLY.into()),
        }
    }

    pub(super) fn input(&mut self, pane_id: PaneId, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
        let bytes = bytes.to_vec();
        self.send(0, ClientMessage::InputBytes { pane_id, bytes })
    }

    /// Blocks until a render delta puts the cursor on `column`. Only one pane may be producing
    /// output at a time.
    pub(super) fn wait_for_cursor(&mut self, column: usize) -> Result<(), Box<dyn Error>> {
        loop {
            if let DaemonMessage::RenderDelta(delta) = self.next()?.payload
                && usize::from(delta.cursor_col) == column
            {
                return Ok(());
            }
        }
    }

    pub(super) fn shutdown(&mut self) -> Result<(), Box<dyn Error>> {
        self.send(0, ClientMessage::Shutdown)
    }
}
