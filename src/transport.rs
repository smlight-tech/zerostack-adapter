// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SMLIGHT

use std::io;
use std::net::IpAddr;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};
use tokio_serial::{
    DataBits, FlowControl, Parity, SerialPort, SerialPortBuilderExt, SerialStream, StopBits,
};

use crate::cobs_link::ZsError;

const BAUD_RATES: [u32; 10] = [
    9600, 19200, 38400, 57600, 115_200, 230_400, 460_800, 921_600, 1_000_000, 2_000_000,
];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub trait Port: AsyncRead + AsyncWrite + Send + Unpin {
    // Drops unsent output so closing never waits on a held CTS line.
    fn discard_output(&mut self) -> io::Result<()>;
}

impl Port for TcpStream {
    fn discard_output(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Port for tokio::io::DuplexStream {
    fn discard_output(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Port for SerialStream {
    fn discard_output(&mut self) -> io::Result<()> {
        self.clear(tokio_serial::ClearBuffer::Output)?;
        self.set_flow_control(FlowControl::None)?;
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Address {
    Serial(String),
    Tcp(String, u16),
}

pub fn parse(address: &str) -> Result<Address, ZsError> {
    if let Some(path) = address.strip_prefix("serial:") {
        return serial_path(path).map(|p| Address::Serial(p.to_owned()));
    }
    if address.starts_with("tls:") {
        return Err(ZsError::Unsupported(
            "tls: transports are not supported".into(),
        ));
    }
    let rest = address
        .strip_prefix("tcp://")
        .or_else(|| address.strip_prefix("tcp:"))
        .ok_or_else(|| {
            ZsError::Invalid(format!("transport {address:?} is not serial: or tcp://"))
        })?;
    let (host, port) = rest
        .rsplit_once(':')
        .ok_or_else(|| ZsError::Invalid(format!("transport {address:?} lacks a port")))?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| ZsError::Invalid(format!("transport port {port:?} is not 1..65535")))?;
    let host = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => match v6.parse::<IpAddr>() {
            Ok(ip @ IpAddr::V6(_)) => ip,
            _ => return Err(ZsError::Invalid(format!("{host:?} is not an IPv6 literal"))),
        },
        None => match host.parse::<IpAddr>() {
            Ok(ip @ IpAddr::V4(_)) => ip,
            _ if dns_name(host) => return Ok(Address::Tcp(host.to_owned(), port)),
            _ => {
                return Err(ZsError::Invalid(format!(
                    "{host:?} is not a host name or IP"
                )));
            }
        },
    };
    if host.is_unspecified() || host.is_multicast() {
        return Err(ZsError::Invalid(format!("{host} is not a unicast address")));
    }
    Ok(Address::Tcp(host.to_string(), port))
}

fn serial_path(path: &str) -> Result<&str, ZsError> {
    let ok = if cfg!(windows) {
        let name = path.strip_prefix(r"\\.\").unwrap_or(path);
        !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    } else {
        path.starts_with('/') && !path.contains('\0')
    };
    if ok {
        Ok(path)
    } else {
        Err(ZsError::Invalid(format!(
            "serial path {path:?} is not valid"
        )))
    }
}

fn dns_name(host: &str) -> bool {
    let name = host.strip_suffix('.').unwrap_or(host);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub async fn open(
    address: &str,
    baud: u32,
    rtscts: bool,
    deadline: Instant,
) -> Result<Box<dyn Port>, ZsError> {
    match parse(address)? {
        Address::Serial(path) => {
            if !BAUD_RATES.contains(&baud) {
                return Err(ZsError::Invalid(format!(
                    "baud rate {baud} is not supported"
                )));
            }
            let flow = if rtscts {
                FlowControl::Hardware
            } else {
                FlowControl::None
            };
            tracing::debug!(
                target: "zh:zerostack:transport",
                "opening serial transport {path} ({baud} baud, rtscts={rtscts})"
            );
            let mut port = tokio_serial::new(&path, baud)
                .data_bits(DataBits::Eight)
                .parity(Parity::None)
                .stop_bits(StopBits::One)
                .flow_control(flow)
                .preserve_dtr_on_open()
                .open_native_async()
                .map_err(|e| ZsError::Transport(format!("opening {path}: {e}")))?;
            #[cfg(unix)]
            port.set_exclusive(true)
                .map_err(|e| ZsError::Transport(format!("locking {path}: {e}")))?;
            if !rtscts && cc_startup(&path) {
                await_ping(&mut port, deadline, |port| {
                    let fail = |e: tokio_serial::Error| ZsError::Transport(e.to_string());
                    port.write_data_terminal_ready(false).map_err(fail)?;
                    port.write_request_to_send(false).map_err(fail)
                })
                .await?;
            }
            Ok(Box::new(port))
        }
        Address::Tcp(host, port) => {
            tracing::debug!(
                target: "zh:zerostack:transport",
                "connecting TCP transport {host}:{port}"
            );
            let bound = deadline.min(Instant::now() + CONNECT_TIMEOUT);
            let stream = timeout_at(bound, TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(|_| ZsError::Timeout(format!("connecting to {host}:{port}")))?
                .map_err(|e| ZsError::Transport(format!("connecting to {host}:{port}: {e}")))?;
            stream
                .set_nodelay(true)
                .map_err(|e| ZsError::Transport(format!("TCP_NODELAY: {e}")))?;
            Ok(Box::new(stream))
        }
    }
}

impl Port for Box<dyn Port> {
    fn discard_output(&mut self) -> io::Result<()> {
        (**self).discard_output()
    }
}

fn is_cc_dongle(product: &str) -> bool {
    let product = product.trim();
    ["SMLIGHT SLZB-07p7", "SMLIGHT SLZB-07p10"]
        .iter()
        .any(|model| product.eq_ignore_ascii_case(model))
}

fn cc_startup(path: &str) -> bool {
    match std::env::var("ZS_CC_STARTUP").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => usb_product(path).is_some_and(|product| is_cc_dongle(&product)),
    }
}

// Device numbers survive symlinks and renamed Docker device mappings.
#[cfg(target_os = "linux")]
fn usb_product(path: &str) -> Option<String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.file_type().is_char_device() {
        return None;
    }
    let dev = metadata.rdev();
    let tty = format!(
        "/sys/dev/char/{}:{}/device",
        libc::major(dev),
        libc::minor(dev)
    );
    let device = std::fs::canonicalize(tty).ok()?;
    device
        .ancestors()
        .find_map(|dir| std::fs::read_to_string(dir.join("product")).ok())
}

#[cfg(not(target_os = "linux"))]
fn usb_product(path: &str) -> Option<String> {
    tokio_serial::available_ports()
        .ok()?
        .into_iter()
        .find_map(|port| {
            if port.port_name == path
                && let tokio_serial::SerialPortType::UsbPort(info) = port.port_type
            {
                return info.product;
            }
            None
        })
}

async fn await_ping<P: AsyncRead + AsyncWrite + Unpin>(
    port: &mut P,
    deadline: Instant,
    release_lines: impl Fn(&mut P) -> Result<(), ZsError>,
) -> Result<(), ZsError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // A reset indication can arrive after the first SYS_PING was lost. Only
    // retry this idempotent probe, before the link owns the serial stream.
    let ping = crate::cobs_link::unpi_encode(&crate::cobs_link::Frame::new(0x21, 1, vec![]));
    let end = deadline.min(Instant::now() + Duration::from_secs(10));
    let mut frame = [0u8; 7];
    let mut attempts = 0;
    while Instant::now() < end {
        // Auto-baud can consume the first ping. Give the dongle three
        // attempts before touching either line, then release both once.
        if attempts == 3 {
            release_lines(port)?;
            frame.fill(0);
        }
        attempts += 1;
        let until = end.min(Instant::now() + Duration::from_millis(350));
        let probe = async {
            port.write_all(&ping).await?;
            loop {
                let b = port.read_u8().await?;
                frame.rotate_left(1);
                frame[6] = b;
                if frame[..4] == [0xfe, 2, 0x61, 1]
                    && frame[1..].iter().fold(0u8, |a, b| a ^ b) == 0
                {
                    return Ok::<(), io::Error>(());
                }
            }
        };
        if let Ok(result) = timeout_at(until, probe).await {
            result.map_err(|e| ZsError::Transport(e.to_string()))?;
            tracing::debug!(target: "zh:zerostack:transport", "CC dongle ready after {attempts} ping(s)");
            return Ok(());
        }
    }
    Err(ZsError::Timeout("waiting for CC dongle SYS_PING".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_or_fail_with_their_code() {
        assert_eq!(
            parse("tcp://192.0.2.5:6638"),
            Ok(Address::Tcp("192.0.2.5".into(), 6638))
        );
        assert_eq!(
            parse("tcp:[fd00::1]:6638"),
            Ok(Address::Tcp("fd00::1".into(), 6638))
        );
        assert_eq!(
            parse("tcp://coordinator.example:1"),
            Ok(Address::Tcp("coordinator.example".into(), 1))
        );
        assert!(matches!(
            parse("tls:host:6638"),
            Err(ZsError::Unsupported(_))
        ));
        for bad in [
            "tcp://0.0.0.0:1",
            "tcp://224.0.0.1:1",
            "tcp://host:0",
            "tcp://-bad:1",
            "udp://host:1",
            "tcp://host",
        ] {
            assert!(matches!(parse(bad), Err(ZsError::Invalid(_))), "{bad}");
        }
        #[cfg(unix)]
        {
            assert_eq!(
                parse("serial:/dev/ttyUSB0"),
                Ok(Address::Serial("/dev/ttyUSB0".into()))
            );
            assert!(matches!(parse("serial:ttyUSB0"), Err(ZsError::Invalid(_))));
        }
    }

    #[test]
    fn matches_only_supported_cc_products() {
        assert!(is_cc_dongle("SMLIGHT SLZB-07p7"));
        assert!(is_cc_dongle("SMLIGHT SLZB-07P10\n"));
        for other in [
            "SMLIGHT SLZB-07",
            "SMLIGHT SLZB-07mg24",
            "SMLIGHT SLZB-07p70",
            "CP210x",
            "",
        ] {
            assert!(!is_cc_dongle(other));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cc_retries_after_reset_indication() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut host, mut peer) = tokio::io::duplex(64);
        let simulated = async {
            let mut b = [0; 5];
            peer.read_exact(&mut b).await.unwrap();
            assert_eq!(b, [0xfe, 0, 0x21, 1, 0x20]);
            peer.write_all(&[0xfe, 6, 0x41, 0x80, 16, 2, 1, 1, 0, 4, 0xd1])
                .await
                .unwrap();
            peer.read_exact(&mut b).await.unwrap();
            assert_eq!(b, [0xfe, 0, 0x21, 1, 0x20]);
            peer.write_all(&[0xfe, 2, 0x61, 1, 0x59, 0x24, 0x1f])
                .await
                .unwrap();
        };
        let (r, ()) = tokio::join!(
            await_ping(
                &mut host,
                Instant::now() + Duration::from_secs(2),
                |_| panic!("unexpected line change")
            ),
            simulated
        );
        r.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn cc_ignores_bad_checksum_and_observes_open_deadline() {
        use tokio::io::AsyncWriteExt;
        let (mut host, mut peer) = tokio::io::duplex(64);
        peer.write_all(&[0xfe, 2, 0x61, 1, 0x59, 0x24, 0])
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_millis(500);
        assert!(matches!(
            await_ping(&mut host, deadline, |_| panic!("unexpected line change")).await,
            Err(ZsError::Timeout(_))
        ));
        assert_eq!(Instant::now(), deadline);
    }

    #[tokio::test(start_paused = true)]
    async fn cc_releases_lines_once_after_three_unanswered_pings() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut host, mut peer) = tokio::io::duplex(64);
        let released = std::cell::Cell::new(false);
        let simulated = async {
            for attempt in 1..=5 {
                let mut ping = [0; 5];
                peer.read_exact(&mut ping).await.unwrap();
                assert_eq!(ping, [0xfe, 0, 0x21, 1, 0x20]);
                assert_eq!(released.get(), attempt > 3);
            }
            peer.write_all(&[0xfe, 2, 0x61, 1, 0x59, 0x24, 0x1f])
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(
            await_ping(&mut host, Instant::now() + Duration::from_secs(3), |_| {
                assert!(!released.replace(true));
                Ok(())
            }),
            simulated
        );
        result.unwrap();
    }
}
