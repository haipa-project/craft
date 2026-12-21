use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use crate::game::EngineBinaries;
use crate::platform::Platform;

use super::wire::{EmptyParams, ProbeReply, RpcClient, COMMAND_PROBE};
use super::{compute_engines_fingerprint, DiscoveredHost, CONNECT_VERSION};

const SCAN_TIMEOUT: Duration = Duration::from_millis(300);
const SCAN_PARALLEL: usize = 64;
const OUTBOUND_TARGET: &str = "8.8.8.8:53";
const DEFAULT_PORT: u16 = 4321;

pub fn scan_engines(
    engines: &EngineBinaries,
    cancel: std::sync::Arc<AtomicBool>,
) -> Result<Vec<DiscoveredHost>> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    crate::engine::probe_engine(&engines.first)?;
    if let Some(second) = &engines.second {
        crate::engine::probe_engine(second)?;
    }
    let subnets = local_subnets()?;
    let addresses = subnet_addrs(&subnets, DEFAULT_PORT);
    probe_addrs(engines, &addresses, cancel)
}

fn subnet_base(ip: Ipv4Addr) -> [u8; 3] {
    let octets = ip.octets();
    [octets[0], octets[1], octets[2]]
}

fn interface_subnet(
    ip: Ipv4Addr,
    prefixlen: u8,
    is_up: bool,
    is_loopback: bool,
    is_link_local: bool,
) -> Option<[u8; 3]> {
    if !is_up || is_loopback || is_link_local || prefixlen > 24 {
        return None;
    }
    if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
        return None;
    }
    Some(subnet_base(ip))
}

fn interface_subnets() -> std::io::Result<Vec<[u8; 3]>> {
    let interfaces = if_addrs::get_if_addrs()?;
    let mut subnets = Vec::new();
    for interface in interfaces {
        let if_addrs::IfAddr::V4(v4) = &interface.addr else {
            continue;
        };
        if let Some(base) = interface_subnet(
            v4.ip,
            v4.prefixlen,
            interface.is_oper_up(),
            interface.is_loopback(),
            interface.is_link_local(),
        ) {
            if !subnets.contains(&base) {
                subnets.push(base);
            }
        }
    }
    Ok(subnets)
}

fn outbound_subnet() -> Result<[u8; 3]> {
    let socket = UdpSocket::bind("0.0.0.0:0")
        .context("cannot open a UDP socket to determine the outbound route")?;
    socket
        .connect(OUTBOUND_TARGET)
        .with_context(|| format!("cannot determine the outbound route to {OUTBOUND_TARGET}"))?;
    let address = socket
        .local_addr()
        .context("cannot read the outbound local address")?;
    match address {
        SocketAddr::V4(address) => {
            let ip = *address.ip();
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                bail!("outbound address {ip} is not a local IPv4 address");
            }
            Ok(subnet_base(ip))
        }
        SocketAddr::V6(_) => bail!("outbound address is not IPv4"),
    }
}

fn local_subnets() -> Result<Vec<[u8; 3]>> {
    let interfaces = interface_subnets();
    if let Ok(subnets) = &interfaces {
        if !subnets.is_empty() {
            return Ok(subnets.clone());
        }
    }
    match outbound_subnet() {
        Ok(subnet) => Ok(vec![subnet]),
        Err(outbound_error) => match interfaces {
            Err(interface_error) => bail!(
                "cannot list local interfaces ({interface_error}) and cannot determine the outbound address ({outbound_error})"
            ),
            Ok(_) => bail!("no local IPv4 network found and cannot determine the outbound address ({outbound_error})"),
        },
    }
}

fn subnet_addrs(subnets: &[[u8; 3]], port: u16) -> Vec<SocketAddr> {
    let mut addresses = Vec::with_capacity(subnets.len() * 254);
    for subnet in subnets {
        for host in 1..=254u8 {
            let ip = Ipv4Addr::new(subnet[0], subnet[1], subnet[2], host);
            addresses.push(SocketAddr::new(IpAddr::V4(ip), port));
        }
    }
    addresses
}

fn probe_host(addr: SocketAddr, timeout: Duration) -> Option<ProbeReply> {
    let stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let _ = stream.set_nodelay(true);
    let mut rpc = RpcClient::new(stream).ok()?;
    let reply = rpc
        .call_versioned::<ProbeReply>(COMMAND_PROBE, &EmptyParams {}, CONNECT_VERSION)
        .ok()?;
    (!reply.stopped).then_some(reply)
}

fn probe_addrs(
    engines: &EngineBinaries,
    addresses: &[SocketAddr],
    cancel: std::sync::Arc<AtomicBool>,
) -> Result<Vec<DiscoveredHost>> {
    if addresses.is_empty() {
        return Ok(Vec::new());
    }
    let next = AtomicUsize::new(0);
    let found = Mutex::new(Vec::new());
    let fingerprints: Mutex<HashMap<Platform, Result<String, String>>> = Mutex::new(HashMap::new());
    let fingerprint_error: Mutex<Option<String>> = Mutex::new(None);
    let workers = SCAN_PARALLEL.min(addresses.len());
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(address) = addresses.get(index).copied() else {
                    return;
                };
                let Some(reply) = probe_host(address, SCAN_TIMEOUT) else {
                    continue;
                };
                let local = {
                    let mut cache = fingerprints.lock().expect("fingerprint cache poisoned");
                    if let Some(entry) = cache.get(&reply.platform) {
                        entry.clone()
                    } else {
                        let computed = compute_engines_fingerprint(engines, reply.platform)
                            .map_err(|error| error.to_string());
                        cache.insert(reply.platform, computed.clone());
                        computed
                    }
                };
                match local {
                    Ok(fingerprint) if fingerprint == reply.fingerprint => {
                        found
                            .lock()
                            .expect("scan results poisoned")
                            .push(DiscoveredHost {
                                address: address.to_string(),
                                platform: reply.platform,
                                fingerprint: reply.fingerprint,
                            });
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let mut slot = fingerprint_error
                            .lock()
                            .expect("fingerprint error slot poisoned");
                        if slot.is_none() {
                            *slot = Some(error);
                        }
                    }
                }
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    if let Some(error) = fingerprint_error
        .into_inner()
        .expect("fingerprint error slot poisoned")
    {
        bail!("cannot compute local engine fingerprint during scan: {error}");
    }
    let mut hosts = found.into_inner().expect("scan results poisoned");
    hosts.sort_by(|left, right| {
        sort_ip(&left.address)
            .cmp(&sort_ip(&right.address))
            .then_with(|| left.address.cmp(&right.address))
    });
    Ok(hosts)
}

fn sort_ip(address: &str) -> Option<IpAddr> {
    address.parse::<SocketAddr>().ok().map(|addr| addr.ip())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn interface_subnet_masks_and_filters() {
        assert_eq!(subnet_base(Ipv4Addr::new(10, 1, 2, 3)), [10, 1, 2]);
        assert_eq!(
            interface_subnet(Ipv4Addr::new(10, 1, 2, 3), 24, true, false, false),
            Some([10, 1, 2])
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(10, 1, 2, 3), 16, true, false, false),
            Some([10, 1, 2])
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(10, 1, 2, 3), 25, true, false, false),
            None
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(10, 1, 2, 3), 32, true, false, false),
            None
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(10, 1, 2, 3), 24, false, false, false),
            None
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(127, 0, 0, 1), 24, true, true, false),
            None
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(127, 0, 0, 1), 24, true, false, false),
            None
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(169, 254, 1, 2), 24, true, false, true),
            None
        );
        assert_eq!(
            interface_subnet(Ipv4Addr::new(169, 254, 1, 2), 24, true, false, false),
            None
        );
    }

    #[test]
    fn subnet_addresses_cover_usable_hosts() {
        assert_eq!(
            DEFAULT_PORT,
            crate::connect::DEFAULT_ADDRESS
                .parse::<SocketAddr>()
                .unwrap()
                .port()
        );
        let addresses = subnet_addrs(&[[10, 1, 2]], DEFAULT_PORT);
        assert_eq!(addresses.len(), 254);
        assert_eq!(addresses[0], "10.1.2.1:4321".parse::<SocketAddr>().unwrap());
        assert_eq!(
            addresses[253],
            "10.1.2.254:4321".parse::<SocketAddr>().unwrap()
        );
        let two = subnet_addrs(&[[10, 1, 2], [192, 168, 0]], 1234);
        assert_eq!(two.len(), 508);
        assert!(two.iter().all(|addr| addr.port() == 1234));
        assert!(two
            .iter()
            .all(|addr| !addr.ip().to_string().starts_with("127.")));
    }

    #[test]
    fn hosts_sort_by_numeric_ip() {
        let mut hosts = [
            DiscoveredHost {
                address: "10.1.2.10:4321".to_string(),
                platform: Platform::Toj,
                fingerprint: "a".to_string(),
            },
            DiscoveredHost {
                address: "10.1.2.2:4321".to_string(),
                platform: Platform::Toj,
                fingerprint: "b".to_string(),
            },
            DiscoveredHost {
                address: "10.1.2.254:4321".to_string(),
                platform: Platform::Toj,
                fingerprint: "c".to_string(),
            },
        ];
        hosts.sort_by(|left, right| {
            sort_ip(&left.address)
                .cmp(&sort_ip(&right.address))
                .then_with(|| left.address.cmp(&right.address))
        });
        let ordered: Vec<&str> = hosts.iter().map(|host| host.address.as_str()).collect();
        assert_eq!(
            ordered,
            ["10.1.2.2:4321", "10.1.2.10:4321", "10.1.2.254:4321"]
        );
    }

    #[test]
    fn probe_host_reads_probe_reply() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
            assert_eq!(request["command"], "probe");
            let reply = ProbeReply {
                version: CONNECT_VERSION,
                platform: Platform::Io,
                fingerprint: "abc".to_string(),
                stopped: false,
            };
            let response = serde_json::json!({"data": reply});
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
        });
        let reply = probe_host(addr, Duration::from_millis(500)).unwrap();
        assert_eq!(reply.version, 1);
        assert_eq!(reply.platform, Platform::Io);
        assert_eq!(reply.fingerprint, "abc");
        assert!(!reply.stopped);
        server.join().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stopped_addr = listener.local_addr().unwrap();
        let stopped_server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let reply = ProbeReply {
                version: CONNECT_VERSION,
                platform: Platform::Toj,
                fingerprint: "def".to_string(),
                stopped: true,
            };
            let response = serde_json::json!({"data": reply});
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
        });
        assert!(probe_host(stopped_addr, Duration::from_millis(500)).is_none());
        stopped_server.join().unwrap();
        let dead = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        assert!(probe_host(dead, Duration::from_millis(100)).is_none());
    }

    #[test]
    fn scan_engines_validates_engine_before_network_scan() {
        let engines = EngineBinaries::single("/nonexistent/haipa_engine");
        let error = scan_engines(&engines, std::sync::Arc::new(AtomicBool::new(false)))
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot start engine service"), "{error}");
    }
}
