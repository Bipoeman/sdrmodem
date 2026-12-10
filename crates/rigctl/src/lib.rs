//! rigctld-compatible TCP server (Hamlib "NET rigctl" text protocol), one per channel, so
//! Gpredict and other Hamlib clients can steer a channel's RX/TX frequency for Doppler
//! correction. Only frequencies have an effect; mode, PTT and other commands are answered
//! with plausible values and ignored.
//!
//! VFO handling matches Gpredict's radio types:
//! - "RX only" / "Simplex": `F`/`f` = RX frequency.
//! - "Duplex": `I`/`i` (split frequency) = TX frequency.
//! - "Duplex TRX": `V Main` / `V Sub` (or VFOA / VFOB) select which frequency `F`/`f` address.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Frequency change requested by a client.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RigEvent {
    SetRx(f64),
    SetTx(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Vfo {
    Main,
    Sub,
}

/// State shared between the server and the engine. The engine updates `rx`/`tx` when the user
/// tunes manually so clients read back what is actually in use.
#[derive(Debug)]
pub struct RigState {
    pub rx: f64,
    pub tx: f64,
    vfo: Vfo,
    split: bool,
    ptt: bool,
}

impl RigState {
    pub fn new(rx: f64, tx: f64) -> Self {
        Self {
            rx,
            tx,
            vfo: Vfo::Main,
            split: false,
            ptt: false,
        }
    }
}

pub type SharedRig = Arc<Mutex<RigState>>;

pub struct RigServer {
    local: SocketAddr,
    pub state: SharedRig,
    shutdown: Arc<AtomicBool>,
    /// True while at least one client is connected (GUI "tracked by rigctld" badge).
    pub connected: Arc<std::sync::atomic::AtomicUsize>,
}

impl RigServer {
    /// Bind and serve. Frequency changes are delivered on the returned receiver.
    pub fn bind(
        addr: SocketAddr,
        name: &str,
        rx: f64,
        tx: f64,
    ) -> std::io::Result<(Self, Receiver<RigEvent>)> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let local = listener.local_addr()?;
        let state: SharedRig = Arc::new(Mutex::new(RigState::new(rx, tx)));
        let shutdown = Arc::new(AtomicBool::new(false));
        let connected = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (tx_ev, rx_ev) = mpsc::channel();
        {
            let state = state.clone();
            let shutdown = shutdown.clone();
            let connected = connected.clone();
            let name = name.to_string();
            thread::Builder::new().name(format!("rigctl-{local}")).spawn(move || {
                while !shutdown.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, peer)) => {
                            tracing::info!(channel = %name, %peer, "rigctl client connected");
                            let (state, ev, sd, conn, name) =
                                (state.clone(), tx_ev.clone(), shutdown.clone(), connected.clone(), name.clone());
                            let _ = thread::Builder::new().name(format!("rigctl-client-{peer}")).spawn(move || {
                                conn.fetch_add(1, Ordering::Relaxed);
                                if let Err(e) = serve(stream, &state, &ev, &sd) {
                                    tracing::debug!(%peer, "rigctl client: {e}");
                                }
                                conn.fetch_sub(1, Ordering::Relaxed);
                                tracing::info!(channel = %name, %peer, "rigctl client disconnected");
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(50)),
                        Err(e) => {
                            tracing::warn!("rigctl accept: {e}");
                            thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            })?;
        }
        Ok((
            Self {
                local,
                state,
                shutdown,
                connected,
            },
            rx_ev,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    pub fn clients(&self) -> usize {
        self.connected.load(Ordering::Relaxed)
    }

    /// Report frequencies changed by someone else (GUI) so clients read them back.
    pub fn update(&self, rx: f64, tx: f64) {
        let mut s = self.state.lock().unwrap();
        s.rx = rx;
        s.tx = tx;
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl Drop for RigServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn serve(
    stream: TcpStream,
    state: &SharedRig,
    ev: &Sender<RigEvent>,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    let mut w = stream.try_clone()?;
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    while !shutdown.load(Ordering::Relaxed) {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
        // Several commands may share a line (rigctl allows that).
        let reply = handle_line(line.trim_end_matches(['\r', '\n']), state, ev);
        match reply {
            Some(text) => w.write_all(text.as_bytes())?,
            None => return Ok(()), // quit
        }
    }
    Ok(())
}

/// Process one request line; `None` means the client asked to quit.
pub fn handle_line(line: &str, state: &SharedRig, ev: &Sender<RigEvent>) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return Some(String::new());
    }
    // Extended response mode: leading '+' (or ';' '|' ',' separators); we answer in plain
    // key: value form for '+', which Hamlib clients accept.
    let (extended, line) = match line.strip_prefix('+') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, line),
    };
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let args: Vec<&str> = parts.collect();
    let ok = |name: &str| {
        if extended {
            format!("{name}:\nRPRT 0\n")
        } else {
            "RPRT 0\n".to_string()
        }
    };
    let einval = "RPRT -1\n".to_string();
    let mut st = state.lock().unwrap();
    let freq_arg = |a: Option<&&str>| {
        a.and_then(|s| s.parse::<f64>().ok())
            .filter(|f| f.is_finite() && *f > 0.0)
    };

    let reply = match cmd {
        "q" | "Q" | "\\quit" | "exit" => return None,
        "F" | "\\set_freq" => match freq_arg(args.first()) {
            Some(f) => {
                if st.vfo == Vfo::Sub {
                    st.tx = f;
                    let _ = ev.send(RigEvent::SetTx(f));
                } else {
                    st.rx = f;
                    let _ = ev.send(RigEvent::SetRx(f));
                }
                ok("set_freq")
            }
            None => einval,
        },
        "f" | "\\get_freq" => {
            let f = if st.vfo == Vfo::Sub { st.tx } else { st.rx };
            if extended {
                format!("get_freq:\nFrequency: {f:.0}\nRPRT 0\n")
            } else {
                format!("{f:.0}\n")
            }
        }
        "I" | "\\set_split_freq" => match freq_arg(args.first()) {
            Some(f) => {
                st.tx = f;
                let _ = ev.send(RigEvent::SetTx(f));
                ok("set_split_freq")
            }
            None => einval,
        },
        "i" | "\\get_split_freq" => {
            if extended {
                format!("get_split_freq:\nTX Frequency: {:.0}\nRPRT 0\n", st.tx)
            } else {
                format!("{:.0}\n", st.tx)
            }
        }
        "V" | "\\set_vfo" => {
            match args.first().map(|s| s.to_ascii_lowercase()) {
                Some(v) if v == "sub" || v == "vfob" || v == "tx" => st.vfo = Vfo::Sub,
                Some(_) => st.vfo = Vfo::Main,
                None => return Some(einval),
            }
            ok("set_vfo")
        }
        "v" | "\\get_vfo" => {
            let v = if st.vfo == Vfo::Sub { "VFOB" } else { "VFOA" };
            if extended {
                format!("get_vfo:\nVFO: {v}\nRPRT 0\n")
            } else {
                format!("{v}\n")
            }
        }
        "S" | "\\set_split_vfo" => {
            st.split = args.first().map(|s| *s == "1").unwrap_or(false);
            ok("set_split_vfo")
        }
        "s" | "\\get_split_vfo" => format!("{}\nVFOB\n", st.split as u8),
        "M" | "\\set_mode" => ok("set_mode"),
        "m" | "\\get_mode" => "FM\n15000\n".to_string(),
        "X" | "\\set_split_mode" => ok("set_split_mode"),
        "x" | "\\get_split_mode" => "FM\n15000\n".to_string(),
        "T" | "\\set_ptt" => {
            st.ptt = args.first().map(|s| *s != "0").unwrap_or(false);
            ok("set_ptt")
        }
        "t" | "\\get_ptt" => format!("{}\n", st.ptt as u8),
        "\\chk_vfo" => "0\n".to_string(),
        "\\dump_state" => dump_state(),
        "\\get_powerstat" => "1\n".to_string(),
        "\\get_info" => "sdrmodem\n".to_string(),
        "l" | "\\get_level" => "0\n".to_string(),
        "u" | "\\get_func" => "0\n".to_string(),
        "1" | "\\dump_caps" => {
            "Caps dump for model: 2\nModel name:\tsdrmodem\nRPRT 0\n".to_string()
        }
        // Anything else: accepted and ignored.
        _ => ok("unknown"),
    };
    Some(reply)
}

/// Minimal `\dump_state` (protocol 0) describing a wide-range FM receiver/transmitter, enough
/// for Hamlib's NET rigctl backend to open the "rig".
fn dump_state() -> String {
    let mut s = String::new();
    s.push_str("0\n"); // protocol version
    s.push_str("2\n"); // rig model (NET rigctl)
    s.push_str("2\n"); // ITU region
                       // RX range: start end modes low_power high_power vfo ant
    s.push_str("100000.000000 6000000000.000000 0x1ff -1 -1 0x3 0x3\n");
    s.push_str("0 0 0 0 0 0 0\n");
    // TX range
    s.push_str("100000.000000 6000000000.000000 0x1ff 1 100000 0x3 0x3\n");
    s.push_str("0 0 0 0 0 0 0\n");
    // Tuning steps, filters
    s.push_str("0x1ff 1\n0 0\n");
    s.push_str("0x1ff 15000\n0 0\n");
    s.push_str("0\n0\n0\n0\n"); // max_rit, max_xit, max_ifshift, announces
    s.push_str("\n\n"); // preamp, attenuator lists
    s.push_str("0x0\n0x0\n0x0\n0x0\n0x0\n0x0\n"); // has_get/set func/level/parm
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn setup() -> (SharedRig, Sender<RigEvent>, Receiver<RigEvent>) {
        let (tx, rx) = mpsc::channel();
        (
            Arc::new(Mutex::new(RigState::new(145_800_000.0, 437_800_000.0))),
            tx,
            rx,
        )
    }

    #[test]
    fn simplex_and_duplex_commands() {
        let (st, tx, rx) = setup();
        assert_eq!(handle_line("f", &st, &tx).unwrap(), "145800000\n");
        assert_eq!(handle_line("F 145825000", &st, &tx).unwrap(), "RPRT 0\n");
        assert_eq!(rx.try_recv().unwrap(), RigEvent::SetRx(145_825_000.0));
        // Gpredict "Duplex": split frequency = TX.
        assert_eq!(handle_line("I 437801200", &st, &tx).unwrap(), "RPRT 0\n");
        assert_eq!(rx.try_recv().unwrap(), RigEvent::SetTx(437_801_200.0));
        assert_eq!(handle_line("i", &st, &tx).unwrap(), "437801200\n");
        // Gpredict "Duplex TRX": VFO Sub selects TX for F/f.
        handle_line("V Sub", &st, &tx);
        handle_line("F 437799000", &st, &tx);
        assert_eq!(rx.try_recv().unwrap(), RigEvent::SetTx(437_799_000.0));
        assert_eq!(handle_line("f", &st, &tx).unwrap(), "437799000\n");
        handle_line("V Main", &st, &tx);
        assert_eq!(handle_line("f", &st, &tx).unwrap(), "145825000\n");
        // Extended responses.
        assert_eq!(
            handle_line("+f", &st, &tx).unwrap(),
            "get_freq:\nFrequency: 145825000\nRPRT 0\n"
        );
        // Ignored commands still succeed; bad args fail; quit ends.
        assert_eq!(handle_line("M FM 15000", &st, &tx).unwrap(), "RPRT 0\n");
        assert_eq!(handle_line("F abc", &st, &tx).unwrap(), "RPRT -1\n");
        assert!(handle_line("q", &st, &tx).is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn tcp_session() {
        let (srv, events) = RigServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            "t",
            144_390_000.0,
            144_390_000.0,
        )
        .unwrap();
        let mut c = TcpStream::connect(srv.local_addr()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"F 144800000\nf\n").unwrap();
        let mut buf = [0u8; 64];
        let mut got = String::new();
        while !got.contains("144800000\n") {
            let n = c.read(&mut buf).unwrap();
            got.push_str(std::str::from_utf8(&buf[..n]).unwrap());
        }
        assert_eq!(got, "RPRT 0\n144800000\n");
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)).unwrap(),
            RigEvent::SetRx(144_800_000.0)
        );
        assert_eq!(srv.clients(), 1);
        srv.update(144_000_000.0, 144_000_000.0);
        c.write_all(b"f\n").unwrap();
        let n = c.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"144000000\n");
    }
}
