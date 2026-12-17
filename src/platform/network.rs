use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::ptr;
use std::time::Duration;
use thiserror::Error;
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("No active USB RNDIS / USB Ethernet adapter with an IPv4 gateway was found.\n  - Enable USB tethering on your Android phone\n  - Or pass `--host <ip>` to connect over Wi-Fi")]
    NoUsbGateway,
    #[error("Win32 GetAdaptersAddresses failed with error code {0}")]
    Win32(u32),
    #[error("Cannot reach {host}:{port} ({reason}).\n  - Enable USB tethering on phone\n  - Tap 'Start service' in your FTP/HTTP app (e.g. Cx File Explorer)\n  - Or pass `--host <ip>` / `--port <port>`")]
    Unreachable {
        host: String,
        port: u16,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct UsbAdapterGateway {
    pub friendly_name: String,
    pub description: String,
    pub gateway_ip: Ipv4Addr,
}

/// Convert a null-terminated UTF-16 pointer to a Rust String.
unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16_lossy(slice)
}

fn is_usb_rndis_adapter(friendly_name: &str, description: &str) -> bool {
    let f = friendly_name.to_ascii_lowercase();
    let d = description.to_ascii_lowercase();
    let matches = |s: &str| {
        s.contains("remote ndis")
            || s.contains("rndis")
            || s.contains("usb ethernet")
            || s.contains("usbncm")
            || s.contains("usb ncm")
            || s.contains("cdc ncm")
    };
    matches(&f) || matches(&d)
}

/// Discover active USB RNDIS / USB Ethernet adapters and their IPv4 default gateways.
pub fn discover_usb_gateways() -> Result<Vec<UsbAdapterGateway>, NetworkError> {
    let mut buf_len: u32 = 16 * 1024;
    let mut buffer: Vec<u8>;

    loop {
        buffer = vec![0u8; buf_len as usize];
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                ptr::null_mut(),
                buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH,
                &mut buf_len,
            )
        };

        if ret == NO_ERROR {
            break;
        } else if ret == ERROR_BUFFER_OVERFLOW {
            continue;
        } else {
            return Err(NetworkError::Win32(ret));
        }
    }

    let mut results = Vec::new();
    let mut current = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;

    while !current.is_null() {
        let adapter = unsafe { &*current };
        if adapter.OperStatus == IfOperStatusUp {
            let friendly_name = unsafe { pwstr_to_string(adapter.FriendlyName) };
            let description = unsafe { pwstr_to_string(adapter.Description) };

            if is_usb_rndis_adapter(&friendly_name, &description) {
                let mut gw = adapter.FirstGatewayAddress;
                while !gw.is_null() {
                    let gw_ref = unsafe { &*gw };
                    let sockaddr = gw_ref.Address.lpSockaddr;
                    if !sockaddr.is_null() && unsafe { (*sockaddr).sa_family } == AF_INET {
                        let sin = unsafe { &*(sockaddr as *const SOCKADDR_IN) };
                        let raw_addr = unsafe { sin.sin_addr.S_un.S_addr };
                        let ip = Ipv4Addr::from(u32::from_be(raw_addr));
                        if !ip.is_unspecified() {
                            results.push(UsbAdapterGateway {
                                friendly_name: friendly_name.clone(),
                                description: description.clone(),
                                gateway_ip: ip,
                            });
                            break;
                        }
                    }
                    gw = gw_ref.Next;
                }
            }
        }
        current = adapter.Next;
    }

    Ok(results)
}

/// Resolve the target host: use `--host` if provided, otherwise auto-discover USB RNDIS gateway.
pub fn resolve_host(explicit_host: Option<&str>) -> Result<String, NetworkError> {
    if let Some(host) = explicit_host {
        return Ok(host.to_string());
    }
    let gateways = discover_usb_gateways()?;
    gateways
        .into_iter()
        .next()
        .map(|g| g.gateway_ip.to_string())
        .ok_or(NetworkError::NoUsbGateway)
}

/// Fast 1.5s TCP connect probe to verify the phone's FTP/HTTP service is listening.
pub fn tcp_probe(host: &str, port: u16) -> Result<(), NetworkError> {
    let addr: SocketAddr = if let Ok(ip) = host.parse::<IpAddr>() {
        SocketAddr::new(ip, port)
    } else {
        // Fallback DNS/socket resolution
        use std::net::ToSocketAddrs;
        (host, port)
            .to_socket_addrs()
            .map_err(|e| NetworkError::Unreachable {
                host: host.to_string(),
                port,
                reason: e.to_string(),
            })?
            .next()
            .ok_or_else(|| NetworkError::Unreachable {
                host: host.to_string(),
                port,
                reason: "address resolution returned no endpoints".to_string(),
            })?
    };

    TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).map_err(|e| {
        NetworkError::Unreachable {
            host: host.to_string(),
            port,
            reason: e.to_string(),
        }
    })?;

    Ok(())
}
