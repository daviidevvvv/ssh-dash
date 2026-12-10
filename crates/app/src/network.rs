use std::net::Ipv4Addr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalNetwork {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) ip: Ipv4Addr,
}

#[cfg(windows)]
pub(crate) fn detect() -> Option<LocalNetwork> {
    use windows::core::GUID;
    use windows::Win32::NetworkManagement::{IpHelper::*, Ndis::NET_LUID_LH};
    use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: balances the successful call on this thread in detect.
            unsafe { CoUninitialize() };
        }
    }

    let ip = ssh_dash_core::local_ipv4()?;
    // SAFETY: all output pointers refer to correctly sized local buffers.
    // COM interfaces are only used on this thread, within the apartment scope.
    unsafe {
        let mut index = 0;
        let mut luid = NET_LUID_LH::default();
        let mut adapter = GUID::zeroed();
        if GetBestInterface(u32::from_ne_bytes([8, 8, 8, 8]), &mut index) != 0
            || ConvertInterfaceIndexToLuid(index, &mut luid).is_err()
            || ConvertInterfaceLuidToGuid(&luid, &mut adapter).is_err()
        {
            return None;
        }
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _apartment = Apartment;
        let manager: INetworkListManager =
            CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL).ok()?;
        let connections = manager.GetNetworkConnections().ok()?;
        let mut detected = None;
        loop {
            let mut item = [None];
            let mut count = 0;
            connections.Next(&mut item, Some(&mut count)).ok()?;
            if count == 0 {
                return detected;
            }
            let Some(connection) = item[0].take() else {
                continue;
            };
            if connection.GetAdapterId().ok() != Some(adapter)
                || !connection
                    .IsConnected()
                    .ok()
                    .is_some_and(|connected| connected.as_bool())
            {
                continue;
            }
            let network = connection.GetNetwork().ok()?;
            let id = network.GetNetworkId().ok()?;
            if id == GUID::zeroed() {
                return None;
            }
            let current = LocalNetwork {
                id: format!("{id:?}"),
                name: network.GetName().ok()?.to_string(),
                ip,
            };
            if detected.as_ref().is_some_and(|prior| prior != &current) {
                return None;
            }
            detected = Some(current);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn detect() -> Option<LocalNetwork> {
    None
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "richiede una rete Windows attiva con route IPv4"]
fn detects_the_connected_windows_profile() {
    let current = detect().expect("profilo Windows della route IPv4");
    assert!(!current.id.is_empty());
    assert!(!current.name.is_empty());
    assert_eq!(Some(current.ip), ssh_dash_core::local_ipv4());
}
