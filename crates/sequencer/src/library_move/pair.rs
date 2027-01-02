//! Pairing two computers on the same network for a library move.
//!
//! 1. [`Beacon`] listens on a TCP port and announces this computer over
//!    mDNS as `_eseq-move._tcp`, while it browses for the others.
//! 2. [`Link::connect`] / [`Link::accept`] run a Noise XX handshake with
//!    fresh keys. Both sides derive the same [`MatchCode`] (three glyph
//!    seeds and three notes) from the handshake hash, so if both screens
//!    show the same code, nobody sits in the middle. Nothing is sent until
//!    both people say the codes match.
//! 3. After that the link carries tagged frames: confirmations, each
//!    side's inventory, a move request, and `.eseqlib` streams, which the
//!    receiver imports exactly as it would a file.
//!
//! Every frame on the wire is a 2-byte big-endian length followed by one
//! Noise message; inside it, a tag byte, a "more follows" byte and data.

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    import_stream, write_archive, ImportOptions, ImportReport, LibraryLayout, Manifest, Progress,
};

pub const SERVICE_TYPE: &str = "_eseq-move._tcp.local.";
/// The port a library move listens on when it is free, so that a computer
/// can also be reached by typing its address.
pub const PREFERRED_PORT: u16 = 47_611;
const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"eseq library move 1";
const NOISE_MAX: usize = 65_535;
const TAG_OVERHEAD: usize = 16;
/// Data per frame, after the tag and more bytes and Noise's tag.
const CHUNK: usize = NOISE_MAX - TAG_OVERHEAD - 2;

/// Note names for the match code, one octave.
pub const NOTE_NAMES: [&str; 12] = [
    "C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
];

/// What one frame is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Tag {
    /// "The codes match" from the other person.
    Confirm = 1,
    /// "They don't match": the other side closes the link.
    Decline = 2,
    /// A library inventory (JSON [`Manifest`]).
    Inventory = 3,
    /// A move request (JSON [`MoveRequest`]).
    Request = 4,
    /// Part of a `.eseqlib` stream.
    Data = 5,
    /// The receiver's summary after a stream (JSON [`Received`]).
    Done = 6,
    /// Something went wrong on the other side (text).
    Error = 7,
}

impl Tag {
    fn from_byte(byte: u8) -> Option<Tag> {
        Some(match byte {
            1 => Tag::Confirm,
            2 => Tag::Decline,
            3 => Tag::Inventory,
            4 => Tag::Request,
            5 => Tag::Data,
            6 => Tag::Done,
            7 => Tag::Error,
            _ => return None,
        })
    }
}

/// A computer found nearby.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nearby {
    /// The instance id it announces (random per window).
    pub id: String,
    pub name: String,
    /// What its library holds, as it describes it.
    pub summary: String,
    pub address: SocketAddr,
}

/// Listens for a paired computer and announces this one.
pub struct Beacon {
    listener: TcpListener,
    pub id: String,
    daemon: Option<mdns_sd::ServiceDaemon>,
    fullname: Option<String>,
    browse: Option<mdns_sd::Receiver<mdns_sd::ServiceEvent>>,
    found: HashMap<String, Nearby>,
    /// Why discovery isn't running, when it isn't. Typing an address still
    /// works.
    pub discovery_error: Option<String>,
}

impl Beacon {
    /// Start listening and announcing as `name`, describing the library as
    /// `summary`.
    pub fn start(name: &str, summary: &str) -> Result<Beacon, String> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PREFERRED_PORT))
            .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))
            .map_err(|error| format!("couldn't listen for a paired computer: {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let id = random_id();
        let mut beacon = Beacon {
            listener,
            id: id.clone(),
            daemon: None,
            fullname: None,
            browse: None,
            found: HashMap::new(),
            discovery_error: None,
        };
        match announce(&id, name, summary, port) {
            Ok((daemon, fullname, browse)) => {
                beacon.daemon = Some(daemon);
                beacon.fullname = Some(fullname);
                beacon.browse = Some(browse);
            }
            Err(error) => beacon.discovery_error = Some(error),
        }
        Ok(beacon)
    }

    pub fn port(&self) -> u16 {
        self.listener
            .local_addr()
            .map(|addr| addr.port())
            .unwrap_or(0)
    }

    /// This computer's addresses on the local network, for someone to type.
    pub fn addresses(&self) -> Vec<SocketAddr> {
        let port = self.port();
        local_ipv4()
            .into_iter()
            .map(|ip| SocketAddr::new(IpAddr::V4(ip), port))
            .collect()
    }

    /// Computers seen so far, by name.
    pub fn nearby(&mut self) -> Vec<Nearby> {
        if let Some(browse) = &self.browse {
            while let Ok(event) = browse.try_recv() {
                match event {
                    mdns_sd::ServiceEvent::ServiceResolved(info) => {
                        let Some(id) = info.get_property_val_str("id").map(str::to_string) else {
                            continue;
                        };
                        if id == self.id {
                            continue;
                        }
                        let Some(ip) = info.get_addresses_v4().into_iter().min() else {
                            continue;
                        };
                        let name = info
                            .get_property_val_str("name")
                            .unwrap_or("A computer")
                            .to_string();
                        let summary = info
                            .get_property_val_str("summary")
                            .unwrap_or("")
                            .to_string();
                        self.found.insert(
                            info.get_fullname().to_string(),
                            Nearby {
                                id,
                                name,
                                summary,
                                address: SocketAddr::new(IpAddr::V4(ip), info.get_port()),
                            },
                        );
                    }
                    mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                        self.found.remove(&fullname);
                    }
                    _ => {}
                }
            }
        }
        let mut nearby: Vec<Nearby> = self.found.values().cloned().collect();
        nearby.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        nearby.dedup_by(|a, b| a.id == b.id);
        nearby
    }

    /// A computer that just connected, if any.
    pub fn accept(&self) -> Option<TcpStream> {
        match self.listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                Some(stream)
            }
            Err(_) => None,
        }
    }
}

impl Drop for Beacon {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            if let Some(fullname) = &self.fullname {
                let _ = daemon.unregister(fullname);
            }
            let _ = daemon.shutdown();
        }
    }
}

type Announcement = (
    mdns_sd::ServiceDaemon,
    String,
    mdns_sd::Receiver<mdns_sd::ServiceEvent>,
);

fn announce(id: &str, name: &str, summary: &str, port: u16) -> Result<Announcement, String> {
    let daemon = mdns_sd::ServiceDaemon::new()
        .map_err(|error| format!("couldn't look for computers nearby: {error}"))?;
    let host = format!("eseq-{id}.local.");
    let properties = [("id", id), ("name", name), ("summary", summary)];
    let info = mdns_sd::ServiceInfo::new(SERVICE_TYPE, id, &host, "", port, &properties[..])
        .map_err(|error| error.to_string())?
        .enable_addr_auto();
    let fullname = info.get_fullname().to_string();
    daemon
        .register(info)
        .map_err(|error| format!("couldn't announce this computer: {error}"))?;
    let browse = daemon
        .browse(SERVICE_TYPE)
        .map_err(|error| format!("couldn't look for computers nearby: {error}"))?;
    Ok((daemon, fullname, browse))
}

fn random_id() -> String {
    let mut seed = Sha256::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    seed.update(nanos.to_le_bytes());
    seed.update(std::process::id().to_le_bytes());
    let local = 0u8;
    seed.update((&local as *const u8 as usize).to_le_bytes());
    super::hex(&seed.finalize()[..8])
}

/// The machine's IPv4 addresses other than loopback, found by asking the
/// OS which interface would route outward (no packet is sent).
fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if let Ok(socket) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        for target in ["192.168.0.1:9", "10.0.0.1:9", "172.16.0.1:9"] {
            if socket.connect(target).is_ok() {
                if let Ok(SocketAddr::V4(addr)) = socket.local_addr() {
                    let ip = *addr.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() && !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
        }
    }
    out
}

/// Three glyph seeds and three notes, the same on both computers only when
/// they share one handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchCode {
    pub glyphs: [u8; 3],
    pub notes: [u8; 3],
}

impl MatchCode {
    pub fn from_handshake(hash: &[u8]) -> MatchCode {
        let digest = Sha256::new()
            .chain_update(b"eseq match code")
            .chain_update(hash)
            .finalize();
        MatchCode {
            glyphs: [digest[0], digest[1], digest[2]],
            notes: [digest[3] % 12, digest[4] % 12, digest[5] % 12],
        }
    }

    pub fn note_names(&self) -> [&'static str; 3] {
        self.notes.map(|note| NOTE_NAMES[note as usize])
    }
}

/// What one side asks for when someone presses Move. `to_asker` and
/// `to_other` are from the asker's point of view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRequest {
    pub to_asker: bool,
    pub to_other: bool,
    pub kinds: Vec<super::Kind>,
}

/// The receiver's summary of a stream, sent back to the sender.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Received {
    pub files: usize,
    pub bytes: u64,
}

/// An encrypted, authenticated connection to the other computer.
pub struct Link {
    stream: TcpStream,
    noise: snow::TransportState,
    pub code: MatchCode,
    pub peer_name: String,
    out: Vec<u8>,
    inbuf: Vec<u8>,
}

impl Link {
    /// Connect to a computer found nearby (or typed in) and shake hands.
    pub fn connect(address: SocketAddr, my_name: &str) -> Result<Link, String> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
            .map_err(|error| format!("couldn't reach {address}: {error}"))?;
        Link::handshake(stream, true, my_name)
    }

    /// Shake hands with a computer that connected to this one's beacon.
    pub fn accept(stream: TcpStream, my_name: &str) -> Result<Link, String> {
        Link::handshake(stream, false, my_name)
    }

    fn handshake(mut stream: TcpStream, initiator: bool, my_name: &str) -> Result<Link, String> {
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .map_err(|error| error.to_string())?;
        let params = NOISE_PARAMS
            .parse()
            .map_err(|error: snow::Error| error.to_string())?;
        let builder = snow::Builder::new(params);
        let keys = builder
            .generate_keypair()
            .map_err(|error| error.to_string())?;
        let builder = snow::Builder::new(
            NOISE_PARAMS
                .parse()
                .map_err(|error: snow::Error| error.to_string())?,
        )
        .local_private_key(&keys.private)
        .and_then(|builder| builder.prologue(PROLOGUE))
        .map_err(|error| error.to_string())?;
        let mut noise = if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .map_err(|error| error.to_string())?;
        let mut buf = vec![0u8; NOISE_MAX];
        let mut payload = vec![0u8; NOISE_MAX];
        let name = my_name.as_bytes();
        let shake = |error: snow::Error| format!("the other computer's handshake failed ({error})");
        let peer_name;
        if initiator {
            let n = noise.write_message(&[], &mut buf).map_err(shake)?;
            write_frame(&mut stream, &buf[..n])?;
            let message = read_frame(&mut stream)?;
            let n = noise.read_message(&message, &mut payload).map_err(shake)?;
            peer_name = String::from_utf8_lossy(&payload[..n]).into_owned();
            let n = noise.write_message(name, &mut buf).map_err(shake)?;
            write_frame(&mut stream, &buf[..n])?;
        } else {
            let message = read_frame(&mut stream)?;
            noise.read_message(&message, &mut payload).map_err(shake)?;
            let n = noise.write_message(name, &mut buf).map_err(shake)?;
            write_frame(&mut stream, &buf[..n])?;
            let message = read_frame(&mut stream)?;
            let n = noise.read_message(&message, &mut payload).map_err(shake)?;
            peer_name = String::from_utf8_lossy(&payload[..n]).into_owned();
        }
        let code = MatchCode::from_handshake(noise.get_handshake_hash());
        let noise = noise.into_transport_mode().map_err(shake)?;
        stream
            .set_read_timeout(None)
            .map_err(|error| error.to_string())?;
        let peer_name = clean_name(&peer_name);
        Ok(Link {
            stream,
            noise,
            code,
            peer_name,
            out: vec![0u8; NOISE_MAX],
            inbuf: vec![0u8; NOISE_MAX],
        })
    }

    /// Send one frame: `data` must fit in one ([`CHUNK`] bytes).
    pub fn send(&mut self, tag: Tag, more: bool, data: &[u8]) -> Result<(), String> {
        debug_assert!(data.len() <= CHUNK);
        let mut plain = Vec::with_capacity(data.len() + 2);
        plain.push(tag as u8);
        plain.push(u8::from(more));
        plain.extend_from_slice(data);
        let n = self
            .noise
            .write_message(&plain, &mut self.out)
            .map_err(|error| error.to_string())?;
        write_frame(&mut self.stream, &self.out[..n])
    }

    /// Send `data` of any length as a run of frames.
    pub fn send_blob(&mut self, tag: Tag, data: &[u8]) -> Result<(), String> {
        let mut chunks = data.chunks(CHUNK).peekable();
        if chunks.peek().is_none() {
            return self.send(tag, false, &[]);
        }
        while let Some(chunk) = chunks.next() {
            self.send(tag, chunks.peek().is_some(), chunk)?;
        }
        Ok(())
    }

    pub fn send_json(&mut self, tag: Tag, value: &impl Serialize) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
        self.send_blob(tag, &bytes)
    }

    /// The next frame.
    pub fn recv(&mut self) -> Result<(Tag, bool, Vec<u8>), String> {
        let message = read_frame(&mut self.stream)?;
        let n = self
            .noise
            .read_message(&message, &mut self.inbuf)
            .map_err(|_| {
                "the connection to the other computer was tampered with or broke".to_string()
            })?;
        if n < 2 {
            return Err("the other computer sent an empty message".into());
        }
        let tag = Tag::from_byte(self.inbuf[0]).ok_or_else(|| {
            "the other computer sent something this eseq doesn't understand".to_string()
        })?;
        Ok((tag, self.inbuf[1] != 0, self.inbuf[2..n].to_vec()))
    }

    /// The rest of a blob whose first frame was `(tag, more, data)`.
    pub fn finish_blob(
        &mut self,
        tag: Tag,
        mut more: bool,
        mut data: Vec<u8>,
    ) -> Result<Vec<u8>, String> {
        while more {
            let (next, next_more, chunk) = self.recv()?;
            if next != tag {
                return Err("the other computer interrupted a message".into());
            }
            data.extend_from_slice(&chunk);
            more = next_more;
        }
        Ok(data)
    }

    /// Wait up to `timeout` for the other side to send something. `Ok(false)`
    /// when nothing came; frames are then read with [`Link::recv`].
    pub fn wait_readable(&self, timeout: Duration) -> Result<bool, String> {
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| error.to_string())?;
        let mut byte = [0u8; 1];
        let result = self.stream.peek(&mut byte);
        let _ = self.stream.set_read_timeout(None);
        match result {
            Ok(0) => Err(format!("{} closed the connection", self.peer_name)),
            Ok(_) => Ok(true),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(format!("lost {}: {error}", self.peer_name)),
        }
    }

    /// Send the `.eseqlib` stream for `manifest`, then wait for the
    /// receiver's summary.
    pub fn send_library(
        &mut self,
        layout: &LibraryLayout,
        manifest: &Manifest,
        progress: &Option<Progress>,
    ) -> Result<Received, String> {
        let mut writer = FrameWriter {
            link: self,
            buffer: Vec::with_capacity(CHUNK),
        };
        write_archive(layout, manifest, &mut writer, progress)?;
        writer.finish()?;
        let (tag, more, data) = self.recv()?;
        let data = self.finish_blob(tag, more, data)?;
        match tag {
            Tag::Done => serde_json::from_slice(&data).map_err(|error| error.to_string()),
            Tag::Error => Err(String::from_utf8_lossy(&data).into_owned()),
            _ => Err("the other computer answered out of turn".into()),
        }
    }

    /// Receive a `.eseqlib` stream and import it, then tell the sender.
    pub fn receive_library(
        &mut self,
        layout: &LibraryLayout,
        options: &ImportOptions,
    ) -> Result<ImportReport, String> {
        let label = self.peer_name.clone();
        let result = {
            let mut reader = FrameReader {
                link: self,
                data: Vec::new(),
                at: 0,
                ended: false,
                error: None,
            };
            let result = import_stream(layout, &mut reader, &label, options);
            // Drain what's left so the link stays in step after a failure.
            let drained = reader.drain();
            match (result, reader.error.take()) {
                (Ok(report), None) => drained.map(|()| report),
                (_, Some(error)) => Err(error),
                (Err(error), None) => Err(error),
            }
        };
        match &result {
            Ok(report) => {
                let summary = Received {
                    files: report.added.values().sum(),
                    bytes: report.bytes_added,
                };
                self.send_json(Tag::Done, &summary)?;
            }
            Err(error) => {
                let _ = self.send_blob(Tag::Error, error.as_bytes());
            }
        }
        result
    }
}

fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let name = name.trim();
    if name.is_empty() {
        "the other computer".into()
    } else {
        name.to_string()
    }
}

fn write_frame(stream: &mut TcpStream, message: &[u8]) -> Result<(), String> {
    let len = u16::try_from(message.len()).map_err(|_| "message too long".to_string())?;
    stream
        .write_all(&len.to_be_bytes())
        .and_then(|()| stream.write_all(message))
        .map_err(|error| format!("lost the other computer: {error}"))
}

fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut len = [0u8; 2];
    stream
        .read_exact(&mut len)
        .map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => "the other computer closed the connection".to_string(),
            _ => format!("lost the other computer: {error}"),
        })?;
    let mut message = vec![0u8; u16::from_be_bytes(len) as usize];
    stream
        .read_exact(&mut message)
        .map_err(|error| format!("lost the other computer: {error}"))?;
    Ok(message)
}

/// Writes a stream as `Data` frames; [`FrameWriter::finish`] ends it.
struct FrameWriter<'a> {
    link: &'a mut Link,
    buffer: Vec<u8>,
}

impl FrameWriter<'_> {
    fn finish(mut self) -> Result<(), String> {
        let rest = std::mem::take(&mut self.buffer);
        self.link.send(Tag::Data, false, &rest)
    }
}

impl Write for FrameWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let room = CHUNK - self.buffer.len();
        let take = room.min(data.len());
        self.buffer.extend_from_slice(&data[..take]);
        if self.buffer.len() == CHUNK {
            let full = std::mem::replace(&mut self.buffer, Vec::with_capacity(CHUNK));
            self.link
                .send(Tag::Data, true, &full)
                .map_err(io::Error::other)?;
        }
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads a stream of `Data` frames until the last one.
struct FrameReader<'a> {
    link: &'a mut Link,
    data: Vec<u8>,
    at: usize,
    ended: bool,
    error: Option<String>,
}

impl FrameReader<'_> {
    fn next_frame(&mut self) -> io::Result<()> {
        let (tag, more, data) = self.link.recv().map_err(io::Error::other)?;
        match tag {
            Tag::Data => {
                self.data = data;
                self.at = 0;
                self.ended = !more;
                Ok(())
            }
            Tag::Error => {
                let text = self
                    .link
                    .finish_blob(tag, more, data)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_else(|error| error);
                self.ended = true;
                self.data.clear();
                self.at = 0;
                self.error = Some(format!("{} stopped sending: {text}", self.link.peer_name));
                Err(io::Error::other(text))
            }
            _ => Err(io::Error::other(
                "the other computer interrupted the library",
            )),
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        while !self.ended {
            self.next_frame().map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

impl Read for FrameReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for FrameReader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.at >= self.data.len() && !self.ended {
            self.next_frame()?;
        }
        Ok(&self.data[self.at..])
    }

    fn consume(&mut self, amount: usize) {
        self.at = (self.at + amount).min(self.data.len());
    }
}

/// The name this computer goes by in the other one's window: the macOS
/// computer name or the host name. `ESEQ_COMPUTER_NAME` overrides it (two
/// windows on one machine, for trying a move).
pub fn computer_name() -> String {
    if let Some(name) = std::env::var("ESEQ_COMPUTER_NAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
    {
        return clean_name(&name);
    }
    #[cfg(target_os = "macos")]
    if let Ok(output) = std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if output.status.success() && !name.is_empty() {
            return clean_name(&name);
        }
    }
    let name = std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    let name = name.trim();
    let name = name.strip_suffix(".local").unwrap_or(name);
    if name.is_empty() {
        "This computer".into()
    } else {
        clean_name(name)
    }
}
