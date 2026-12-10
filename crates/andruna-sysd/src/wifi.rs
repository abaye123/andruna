//! The PC's Wi-Fi adapter for the system server's `wifi` service (ADR 0124):
//! whether there is one, whether it is connected, and its IPv4 address.
//! sysd sends it as the `wifi` control line when the system server starts
//! and when it changes: [`crate::network`] follows it with the network, so
//! an adapter that is plugged in or removed is noticed.
//!
//! An adapter that is present but not connected may have its radio on or
//! off; Andruna does not read the radio state, and the service reports it
//! as unknown rather than guessing.

use std::net::Ipv4Addr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    /// No Wi-Fi adapter.
    #[default]
    Absent,
    /// An adapter that is not connected (radio on or off).
    Disconnected,
    Connected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WifiState {
    pub link: Link,
    /// The connected adapter's IPv4 address.
    pub ipv4: Option<Ipv4Addr>,
}

/// The `wifi` control line: `wifi <absent|disconnected|connected> <ipv4|->`.
pub fn line(s: &WifiState) -> String {
    format!(
        "wifi {} {}\n",
        match s.link {
            Link::Absent => "absent",
            Link::Disconnected => "disconnected",
            Link::Connected => "connected",
        },
        s.ipv4.map_or("-".to_string(), |a| a.to_string())
    )
}

/// The Wi-Fi adapter now (`GetIfTable2`, `GetUnicastIpAddressTable`).
pub fn state() -> WifiState {
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, GetUnicastIpAddressTable, MIB_IF_TABLE2,
        MIB_UNICASTIPADDRESS_TABLE,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::AF_INET;

    let mut link = Link::Absent;
    let mut index = None;
    let mut table: *mut MIB_IF_TABLE2 = core::ptr::null_mut();
    // SAFETY: `table` is a valid out pointer; the table is freed below.
    if unsafe { GetIfTable2(&mut table) }.is_ok() && !table.is_null() {
        // SAFETY: GetIfTable2 returned a table of NumEntries rows.
        let rows = unsafe {
            core::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        };
        for r in rows {
            // IF_TYPE_IEEE80211; hardware interfaces only (not filters or
            // virtual adapters).
            if r.Type != 71 || (r.InterfaceAndOperStatusFlags._bitfield & 1) == 0 {
                continue;
            }
            if r.OperStatus == IfOperStatusUp {
                link = Link::Connected;
                index = Some(r.InterfaceIndex);
                break;
            }
            link = Link::Disconnected;
        }
        // SAFETY: the table GetIfTable2 allocated.
        unsafe { FreeMibTable(table as *const core::ffi::c_void) };
    }
    let mut ipv4 = None;
    if let Some(index) = index {
        let mut t: *mut MIB_UNICASTIPADDRESS_TABLE = core::ptr::null_mut();
        // SAFETY: `t` is a valid out pointer; the table is freed below.
        if unsafe { GetUnicastIpAddressTable(AF_INET, &mut t) }.is_ok() && !t.is_null() {
            // SAFETY: the table has NumEntries rows.
            let rows = unsafe {
                core::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize)
            };
            if let Some(r) = rows.iter().find(|r| r.InterfaceIndex == index) {
                // SAFETY: an AF_INET row holds an IPv4 address.
                let a = unsafe { r.Address.Ipv4.sin_addr.S_un.S_addr };
                ipv4 = Some(Ipv4Addr::from(u32::from_be(a)));
            }
            // SAFETY: the table GetUnicastIpAddressTable allocated.
            unsafe { FreeMibTable(t as *const core::ffi::c_void) };
        }
    }
    WifiState { link, ipv4 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_lines() {
        let s = WifiState {
            link: Link::Connected,
            ipv4: Some(Ipv4Addr::new(192, 168, 1, 7)),
        };
        assert_eq!(line(&s), "wifi connected 192.168.1.7\n");
        let s = WifiState {
            link: Link::Absent,
            ipv4: None,
        };
        assert_eq!(line(&s), "wifi absent -\n");
        // Reads the PC's adapters without failing.
        let _ = state();
    }
}
