//! Helpers shared by the network SDR clients (rtl_tcp, SpyServer).

use std::io::{self, Read};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::{DeviceError, Result};

/// Connect timeout for network SDRs.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolve `host`, `host:port`, `[v6]` or `[v6]:port`, using `default_port` when none is given.
pub fn resolve(addr: &str, default_port: u16) -> Result<Vec<SocketAddr>> {
    let addr = addr.trim();
    let addr = addr
        .strip_prefix("tcp://")
        .or_else(|| addr.strip_prefix("sdr://"))
        .unwrap_or(addr)
        .trim_end_matches('/');
    if addr.is_empty() {
        return Err(DeviceError::Config("empty network address".into()));
    }
    let with_port = if addr.parse::<SocketAddr>().is_ok() {
        addr.to_string()
    } else if addr.starts_with('[') {
        // "[v6]" without a port
        format!("{addr}:{default_port}")
    } else if addr.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{addr}]:{default_port}")
    } else if addr
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
    {
        addr.to_string()
    } else {
        format!("{addr}:{default_port}")
    };
    let v: Vec<SocketAddr> = with_port
        .to_socket_addrs()
        .map_err(|e| DeviceError::NotFound(format!("cannot resolve '{addr}': {e}")))?
        .collect();
    if v.is_empty() {
        return Err(DeviceError::NotFound(format!("cannot resolve '{addr}'")));
    }
    Ok(v)
}

/// Connect to the first address that answers.
pub fn connect(addr: &str, default_port: u16, what: &str) -> Result<TcpStream> {
    let mut last = None;
    for a in resolve(addr, default_port)? {
        match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = Some((a, e)),
        }
    }
    let (a, e) = last.expect("resolve returns at least one address");
    Err(DeviceError::NotFound(format!(
        "no {what} at {a}: {e} (is the server running and reachable?)"
    )))
}

/// `read_exact` that maps errors to a driver error naming `what`.
pub fn read_exact(s: &mut impl Read, buf: &mut [u8], what: &str) -> Result<()> {
    s.read_exact(buf).map_err(|e| {
        DeviceError::Driver(match e.kind() {
            io::ErrorKind::UnexpectedEof => format!("{what}: connection closed by the server"),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                format!("{what}: no answer from the server")
            }
            _ => format!("{what}: {e}"),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_forms() {
        let p = |s: &str| resolve(s, 1234).unwrap()[0];
        assert_eq!(p("127.0.0.1").to_string(), "127.0.0.1:1234");
        assert_eq!(p("127.0.0.1:5555").to_string(), "127.0.0.1:5555");
        assert_eq!(p("tcp://127.0.0.1:7/").to_string(), "127.0.0.1:7");
        assert_eq!(p("sdr://127.0.0.1:5555").to_string(), "127.0.0.1:5555");
        assert_eq!(p("::1").to_string(), "[::1]:1234");
        assert_eq!(p("[::1]").to_string(), "[::1]:1234");
        assert_eq!(p("[::1]:99").to_string(), "[::1]:99");
        assert_eq!(p("localhost:42").port(), 42);
        assert!(resolve("", 1).is_err());
    }
}
