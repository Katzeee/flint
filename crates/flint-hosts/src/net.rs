//! OS lookup for local TCP ports actively listened on by a given process ID.

/// Returns sorted, deduplicated TCP ports currently in LISTEN state owned by `pid`.
pub fn listening_tcp_ports(pid: u32) -> Vec<u16> {
    #[cfg(windows)]
    {
        windows_impl::listening_tcp_ports(pid)
    }
    #[cfg(target_os = "linux")]
    {
        linux_impl::listening_tcp_ports(pid)
    }
    #[cfg(target_os = "macos")]
    {
        macos_impl::listening_tcp_ports(pid)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        Vec::new()
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::collections::BTreeSet;
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP_STATE_LISTEN, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
            MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
        },
        Networking::WinSock::{AF_INET, AF_INET6},
    };

    pub(super) fn listening_tcp_ports(pid: u32) -> Vec<u16> {
        let mut ports = BTreeSet::new();
        collect_v4(pid, &mut ports);
        collect_v6(pid, &mut ports);
        ports.into_iter().collect()
    }

    fn collect_v4(pid: u32, ports: &mut BTreeSet<u16>) {
        let mut size = 0u32;
        let rc = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return;
        }
        let mut buf = vec![0u8; size as usize];
        let rc = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != NO_ERROR {
            return;
        }
        let table = unsafe { &*(buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>()) };
        let count = table.dwNumEntries as usize;
        let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), count) };
        for row in rows {
            if row.dwOwningPid == pid && row.dwState == MIB_TCP_STATE_LISTEN as u32 {
                let port = u16::from_be(row.dwLocalPort as u16);
                if port != 0 {
                    ports.insert(port);
                }
            }
        }
        let _ = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
    }

    fn collect_v6(pid: u32, ports: &mut BTreeSet<u16>) {
        let mut size = 0u32;
        let rc = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &mut size,
                0,
                u32::from(AF_INET6),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != ERROR_INSUFFICIENT_BUFFER || size == 0 {
            return;
        }
        let mut buf = vec![0u8; size as usize];
        let rc = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(AF_INET6),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if rc != NO_ERROR {
            return;
        }
        let table = unsafe { &*(buf.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>()) };
        let count = table.dwNumEntries as usize;
        let rows = unsafe { std::slice::from_raw_parts(table.table.as_ptr(), count) };
        for row in rows {
            if row.dwOwningPid == pid && row.dwState == MIB_TCP_STATE_LISTEN as u32 {
                let port = u16::from_be(row.dwLocalPort as u16);
                if port != 0 {
                    ports.insert(port);
                }
            }
        }
        let _ = std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
    }
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use std::{
        collections::{BTreeSet, HashSet},
        fs,
    };

    pub(super) fn listening_tcp_ports(pid: u32) -> Vec<u16> {
        let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            return Vec::new();
        };
        let mut inodes = HashSet::new();
        for entry in entries.flatten() {
            if let Ok(target) = fs::read_link(entry.path()) {
                let text = target.to_string_lossy();
                if let Some(inode) = text.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']')) {
                    inodes.insert(inode.to_owned());
                }
            }
        }
        if inodes.is_empty() {
            return Vec::new();
        }
        let mut ports = BTreeSet::new();
        for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(text) = fs::read_to_string(table) else {
                continue;
            };
            for line in text.lines().skip(1) {
                let cols: Vec<_> = line.split_whitespace().collect();
                if cols.len() < 10 || cols[3] != "0A" || !inodes.contains(cols[9]) {
                    continue;
                }
                if let Some((_, hex_port)) = cols[1].rsplit_once(':') {
                    if let Ok(port) = u16::from_str_radix(hex_port, 16) {
                        if port != 0 {
                            ports.insert(port);
                        }
                    }
                }
            }
        }
        ports.into_iter().collect()
    }
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use std::{collections::BTreeSet, process::Command};

    pub(super) fn listening_tcp_ports(pid: u32) -> Vec<u16> {
        let Ok(output) = Command::new("lsof")
            .args(["-nP", "-a", "-p", &pid.to_string(), "-iTCP", "-sTCP:LISTEN", "-Fn"])
            .output()
        else {
            return Vec::new();
        };
        let mut ports = BTreeSet::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(addr) = line.strip_prefix('n') {
                if let Some((_, port_str)) = addr.rsplit_once(':') {
                    if let Ok(port) = port_str.parse::<u16>() {
                        if port != 0 {
                            ports.insert(port);
                        }
                    }
                }
            }
        }
        ports.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn discovers_tcp_listener_owned_by_current_process() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let ports = listening_tcp_ports(std::process::id());
        assert!(
            ports.contains(&port),
            "expected port {port} in current process listeners {ports:?}"
        );
        drop(listener);
    }
}
