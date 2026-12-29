//! The listening port and the addresses of this Mac.

use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdListener};

use tokio::net::TcpListener;

pub fn listen(port: u16) -> std::io::Result<TcpListener> {
    let listener = StdListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))?;
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}

/// Home networks first, then a private network such as Tailscale, then the rest. The local name
/// comes last: it survives a change of address.
pub fn addresses() -> Vec<String> {
    let mut found = interfaces();
    found.sort_by_key(|ip| rank(*ip));
    found.dedup();
    let mut all: Vec<String> = found.iter().take(6).map(ToString::to_string).collect();
    all.extend(local_name());
    all
}

fn rank(ip: Ipv4Addr) -> u8 {
    match ip.octets() {
        [100, b, ..] if b & 0xC0 == 64 => 1,
        _ if ip.is_private() => 0,
        _ => 2,
    }
}

fn interfaces() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list`, read until its end and freed once.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut at = list;
        while let Some(entry) = at.as_ref() {
            at = entry.ifa_next;
            let up = entry.ifa_flags & libc::IFF_UP as u32 != 0 && entry.ifa_flags & libc::IFF_LOOPBACK as u32 == 0;
            let Some(address) = entry.ifa_addr.as_ref().filter(|a| up && i32::from(a.sa_family) == libc::AF_INET) else { continue };
            let address = &*std::ptr::from_ref(address).cast::<libc::sockaddr_in>();
            let ip = Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr));
            if !ip.is_link_local() && !ip.is_unspecified() {
                out.push(ip);
            }
        }
        libc::freeifaddrs(list);
    }
    out
}

fn local_name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is ours, and its last byte is left at zero.
    let done = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) };
    let end = buffer.iter().position(|b| *b == 0)?;
    let name = std::str::from_utf8(&buffer[..end]).ok()?;
    (done == 0 && name.ends_with(".local") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_comes_before_tailscale_and_the_internet() {
        let mut all = [Ipv4Addr::new(82, 1, 2, 3), Ipv4Addr::new(100, 101, 2, 3), Ipv4Addr::new(192, 168, 1, 9), Ipv4Addr::new(100, 1, 2, 3)];
        all.sort_by_key(|ip| rank(*ip));
        assert_eq!(all.map(|ip| ip.octets()[0]), [192, 100, 82, 100]);
        assert_eq!(all[1].octets()[1], 101);
    }
}
