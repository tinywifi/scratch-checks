//! The networks this computer is connected to.

use std::net::Ipv4Addr;

/// An address of this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub ip: Ipv4Addr,
    /// What the system calls the connection, such as `Wi-Fi`, exactly as it says it. Empty
    /// if it has no name for it, as macOS for most tunnels.
    pub name: String,
}

/// All IPv4 addresses of this computer, also the one by which it only reaches itself. Empty
/// if the system does not tell.
#[cfg(windows)]
pub fn addresses() -> Vec<Address> {
    use windows::Win32::NetworkManagement::IpHelper::IP_ADAPTER_ADDRESSES_LH;
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::SOCKADDR_IN;

    let mut all = Vec::new();
    let list = adapters().unwrap_or_default();
    if list.is_empty() {
        return all;
    }
    let mut adapter = list.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: the system has filled the list. Its pointers lead into the list itself or are
    // null at the end, and the addresses are IPv4, since only those were asked for.
    unsafe {
        while let Some(this) = adapter.as_ref() {
            adapter = this.Next;
            if this.OperStatus != IfOperStatusUp {
                continue;
            }
            let mut address = this.FirstUnicastAddress;
            while let Some(one) = address.as_ref() {
                address = one.Next;
                let socket = one.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                all.push(Address {
                    ip: (*socket).sin_addr.into(),
                    name: String::from_utf16_lossy(this.FriendlyName.as_wide()),
                });
            }
        }
    }
    all
}

/// What `GetAdaptersAddresses` writes, in memory that is aligned for it.
#[cfg(windows)]
fn adapters() -> Option<Vec<u64>> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, FreeLibrary};
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GET_ADAPTERS_ADDRESSES_FLAGS, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::AF_INET;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{s, w};

    type GetAdaptersAddresses = unsafe extern "system" fn(
        u32,
        GET_ADAPTERS_ADDRESSES_FLAGS,
        *const c_void,
        *mut IP_ADAPTER_ADDRESSES_LH,
        *mut u32,
    ) -> u32;

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    // SAFETY: the type is the documented signature, and `size` is the length of the buffer in
    // bytes. The library is let go of after the last call.
    unsafe {
        // Loaded only while it is needed, because most people never pair two computers.
        let library =
            LoadLibraryExW(w!("iphlpapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let list = GetProcAddress(library, s!("GetAdaptersAddresses")).and_then(|found| {
            let ask: GetAdaptersAddresses = std::mem::transmute(found);
            // Microsoft advises to begin with this. A connection can come up between two tries.
            let mut size = 15 << 10;
            for _ in 0..3 {
                let mut list = vec![0u64; (size as usize).div_ceil(8)];
                let start = list.as_mut_ptr().cast();
                let answer = ask(AF_INET.0.into(), flags, std::ptr::null(), start, &mut size);
                if answer == ERROR_SUCCESS.0 {
                    return Some(list);
                }
                if answer != ERROR_BUFFER_OVERFLOW.0 {
                    break;
                }
            }
            None
        });
        let _ = FreeLibrary(library);
        list
    }
}

/// All IPv4 addresses of this computer, also the one by which it only reaches itself. Empty
/// if the system does not tell.
#[cfg(unix)]
pub fn addresses() -> Vec<Address> {
    let mut all = Vec::new();
    let mut first = std::ptr::null_mut();
    // SAFETY: the list that the system gives is read before it is freed. Its pointers are valid
    // or null, and what an address is made of goes by its family.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return all;
        }
        let mut next = first;
        while let Some(this) = next.as_ref() {
            next = this.ifa_next;
            let is_ipv4 = |address: &libc::sockaddr| i32::from(address.sa_family) == libc::AF_INET;
            if !this.ifa_addr.as_ref().is_some_and(is_ipv4) {
                continue;
            }
            let socket = this.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned();
            let device = std::ffi::CStr::from_ptr(this.ifa_name).to_string_lossy();
            all.push(Address {
                ip: Ipv4Addr::from(u32::from_be(socket.sin_addr.s_addr)),
                name: name_of(&device).unwrap_or_default(),
            });
        }
        libc::freeifaddrs(first);
    }
    all
}

/// Linux has no other name for it.
#[cfg(all(unix, not(target_os = "macos")))]
fn name_of(device: &str) -> Option<String> {
    Some(device.to_string())
}

#[cfg(target_os = "macos")]
fn name_of(device: &str) -> Option<String> {
    use objc2_core_foundation::{CFArray, CFRetained, CFString};

    // SAFETY: what a function with `Copy` in its name returns belongs to the caller. The names
    // belong to the interfaces, and those to the list, which is there until the end.
    unsafe {
        let all: CFRetained<CFArray> = CFRetained::from_raw(SCNetworkInterfaceCopyAll()?);
        let text = |name: *const CFString| name.as_ref().map(CFString::to_string);
        let mut interfaces = (0..all.count()).map(|at| all.value_at_index(at));
        let this = interfaces
            .find(|one| text(SCNetworkInterfaceGetBSDName(*one)).as_deref() == Some(device))?;
        text(SCNetworkInterfaceGetLocalizedDisplayName(this))
    }
}

#[cfg(target_os = "macos")]
#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCNetworkInterfaceCopyAll() -> Option<std::ptr::NonNull<objc2_core_foundation::CFArray>>;
    fn SCNetworkInterfaceGetBSDName(
        interface: *const std::ffi::c_void,
    ) -> *const objc2_core_foundation::CFString;
    fn SCNetworkInterfaceGetLocalizedDisplayName(
        interface: *const std::ffi::c_void,
    ) -> *const objc2_core_foundation::CFString;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a tool of the system says, to compare with.
    #[cfg(any(windows, target_os = "macos"))]
    fn told(program: &str, args: &[&str]) -> String {
        let output = std::process::Command::new(program).args(args).output();
        String::from_utf8_lossy(&output.unwrap().stdout).into_owned()
    }

    #[test]
    fn every_address_has_the_name_of_its_connection() {
        let all = addresses();
        let own = all.iter().find(|one| one.ip == Ipv4Addr::LOCALHOST);
        let own = own.expect("the address by which a computer reaches itself");
        #[cfg(target_os = "linux")]
        assert_eq!(own.name, "lo");
        #[cfg(windows)]
        {
            assert!(!own.name.is_empty());
            let ask = "Get-NetIPAddress -AddressFamily IPv4 | \
                       ForEach-Object { \"$($_.IPAddress) $($_.InterfaceAlias)\" }";
            let told = told("powershell", &["-NoProfile", "-Command", ask]);
            for Address { ip, name } in &all {
                let line = format!("{ip} {name}");
                assert!(told.lines().any(|told| told == line), "{line}: {told}");
            }
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(own.name, "");
            let told = told("networksetup", &["-listallhardwareports"]);
            let mut named = all.iter().filter(|one| !one.name.is_empty()).peekable();
            assert!(named.peek().is_some(), "{all:?}: {told}");
            for one in named {
                let line = format!("Hardware Port: {}", one.name);
                assert!(told.lines().any(|told| told == line), "{line}: {told}");
            }
        }
    }
}
