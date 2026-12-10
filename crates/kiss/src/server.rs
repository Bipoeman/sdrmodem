//! KISS-over-TCP server: one listener per channel, any number of clients.
//!
//! Received frames are broadcast to every client. Each client has its own writer thread and a
//! bounded queue, so a slow or stalled client never blocks the DSP thread (its frames are
//! dropped and counted instead). Frames sent *by* clients are decoded and delivered to an
//! `mpsc` channel (used for TX from P3 on; until then they are logged and discarded).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::{Decoder, KissFrame};

const CLIENT_QUEUE: usize = 256;

struct Client {
    peer: SocketAddr,
    tx: SyncSender<Arc<Vec<u8>>>,
    alive: Arc<AtomicBool>,
}

/// Frame received from a TCP client.
#[derive(Debug)]
pub struct Inbound {
    pub peer: SocketAddr,
    pub frame: KissFrame,
}

#[derive(Default, Debug)]
pub struct ServerStats {
    pub frames_sent: AtomicU64,
    pub frames_dropped: AtomicU64,
    pub clients_total: AtomicU64,
}

pub struct KissServer {
    local: SocketAddr,
    clients: Arc<Mutex<Vec<Client>>>,
    shutdown: Arc<AtomicBool>,
    stats: Arc<ServerStats>,
    /// KISS port nibble stamped on outgoing data frames.
    port_nibble: u8,
    name: String,
}

impl KissServer {
    /// Bind and start accepting. `name` labels log messages (e.g. the channel name).
    pub fn bind(addr: SocketAddr, name: &str) -> std::io::Result<(Self, Receiver<Inbound>)> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let local = listener.local_addr()?;
        let clients: Arc<Mutex<Vec<Client>>> = Arc::default();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(ServerStats::default());
        let (in_tx, in_rx) = mpsc::channel();

        {
            let clients = clients.clone();
            let shutdown = shutdown.clone();
            let stats = stats.clone();
            let name = name.to_string();
            thread::Builder::new()
                .name(format!("kiss-accept-{local}"))
                .spawn(move || {
                    while !shutdown.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((stream, peer)) => {
                                stats.clients_total.fetch_add(1, Ordering::Relaxed);
                                tracing::info!(channel = %name, %peer, "KISS client connected");
                                if let Err(e) = spawn_client(
                                    stream,
                                    peer,
                                    &clients,
                                    in_tx.clone(),
                                    &shutdown,
                                    &name,
                                ) {
                                    tracing::warn!(%peer, "KISS client setup failed: {e}");
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(50));
                            }
                            Err(e) => {
                                tracing::warn!("KISS accept error: {e}");
                                thread::sleep(Duration::from_millis(200));
                            }
                        }
                    }
                })?;
        }
        Ok((
            Self {
                local,
                clients,
                shutdown,
                stats,
                port_nibble: 0,
                name: name.to_string(),
            },
            in_rx,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn stats(&self) -> &ServerStats {
        &self.stats
    }

    pub fn client_count(&self) -> usize {
        let mut c = self.clients.lock().unwrap();
        c.retain(|c| c.alive.load(Ordering::Relaxed));
        c.len()
    }

    /// Send an AX.25 frame (no FCS) to all clients as a KISS data frame.
    pub fn broadcast(&self, ax25: &[u8]) {
        let bytes = Arc::new(KissFrame::data(self.port_nibble, ax25.to_vec()).encode());
        let mut clients = self.clients.lock().unwrap();
        clients.retain(|c| c.alive.load(Ordering::Relaxed));
        for c in clients.iter() {
            match c.tx.try_send(bytes.clone()) {
                Ok(()) => {
                    self.stats.frames_sent.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Full(_)) => {
                    self.stats.frames_dropped.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(channel = %self.name, peer = %c.peer, "KISS client too slow, frame dropped");
                }
                Err(TrySendError::Disconnected(_)) => c.alive.store(false, Ordering::Relaxed),
            }
        }
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        self.clients.lock().unwrap().clear(); // drops senders → writer threads exit
    }
}

impl Drop for KissServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_client(
    stream: TcpStream,
    peer: SocketAddr,
    clients: &Arc<Mutex<Vec<Client>>>,
    inbound: mpsc::Sender<Inbound>,
    shutdown: &Arc<AtomicBool>,
    name: &str,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    let alive = Arc::new(AtomicBool::new(true));
    let (tx, rx) = mpsc::sync_channel::<Arc<Vec<u8>>>(CLIENT_QUEUE);

    let mut wstream = stream.try_clone()?;
    let walive = alive.clone();
    thread::Builder::new()
        .name(format!("kiss-tx-{peer}"))
        .spawn(move || {
            for bytes in rx {
                if wstream.write_all(&bytes).is_err() {
                    break;
                }
            }
            walive.store(false, Ordering::Relaxed);
            let _ = wstream.shutdown(std::net::Shutdown::Both);
        })?;

    let mut rstream = stream;
    let ralive = alive.clone();
    let shutdown = shutdown.clone();
    let name = name.to_string();
    thread::Builder::new()
        .name(format!("kiss-rx-{peer}"))
        .spawn(move || {
            let mut dec = Decoder::new();
            let mut buf = [0u8; 2048];
            let mut frames = Vec::new();
            while ralive.load(Ordering::Relaxed) && !shutdown.load(Ordering::Relaxed) {
                match rstream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        dec.push(&buf[..n], &mut frames);
                        for frame in frames.drain(..) {
                            if inbound.send(Inbound { peer, frame }).is_err() {
                                // Nobody listening for TX frames; keep the connection anyway.
                            }
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
            ralive.store(false, Ordering::Relaxed);
            tracing::info!(channel = %name, %peer, "KISS client disconnected");
        })?;

    clients.lock().unwrap().push(Client { peer, tx, alive });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connect(addr: SocketAddr) -> TcpStream {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s
    }

    fn wait_clients(srv: &KissServer, n: usize) {
        for _ in 0..100 {
            if srv.client_count() == n {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("expected {n} clients, have {}", srv.client_count());
    }

    fn read_frames(s: &mut TcpStream, want: usize) -> Vec<KissFrame> {
        let mut dec = Decoder::new();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        while out.len() < want {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "connection closed");
            dec.push(&buf[..n], &mut out);
        }
        out
    }

    #[test]
    fn broadcast_to_multiple_clients() {
        let (srv, _rx) = KissServer::bind("127.0.0.1:0".parse().unwrap(), "test").unwrap();
        let mut a = connect(srv.local_addr());
        let mut b = connect(srv.local_addr());
        wait_clients(&srv, 2);
        srv.broadcast(&[1, 2, 0xC0, 3]);
        srv.broadcast(&[4, 5]);
        for s in [&mut a, &mut b] {
            let f = read_frames(s, 2);
            assert_eq!(f[0], KissFrame::data(0, vec![1, 2, 0xC0, 3]));
            assert_eq!(f[1].data, vec![4, 5]);
        }
        drop(a);
        wait_clients(&srv, 1);
    }

    #[test]
    fn inbound_frames_delivered() {
        let (srv, rx) = KissServer::bind("127.0.0.1:0".parse().unwrap(), "test").unwrap();
        let mut c = connect(srv.local_addr());
        c.write_all(&KissFrame::data(0, b"hello".to_vec()).encode())
            .unwrap();
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got.frame.data, b"hello");
    }
}
