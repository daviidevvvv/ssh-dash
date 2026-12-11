use std::net::Ipv4Addr;

use ssh_dash_core::{confirms_network_host, state::NetworkGroups, subnet_base, SshHost};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalNetwork {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) ip: Ipv4Addr,
    pub(crate) gateway: Option<String>,
}

fn unique_group(groups: impl IntoIterator<Item = String>) -> Option<String> {
    let mut groups = groups.into_iter();
    let first = groups.next()?;
    groups.all(|group| group == first).then_some(first)
}

pub(crate) fn recovery_candidates(
    local_ip: Ipv4Addr,
    hosts: &[SshHost],
    groups: &NetworkGroups,
) -> Vec<(String, SshHost)> {
    let subnet = subnet_base(local_ip);
    hosts
        .iter()
        .filter_map(|host| {
            let group = groups.group(&host.alias, host.alternate_aliases())?;
            let ip = host.host_name.parse::<Ipv4Addr>().ok()?;
            (host.is_direct() && ip != local_ip && subnet_base(ip) == subnet)
                .then(|| (group.to_owned(), host.clone()))
        })
        .collect()
}

pub(crate) async fn recover_group(candidates: Vec<(String, SshHost)>) -> Option<String> {
    const PARALLEL: usize = 8;
    let mut candidates = candidates.into_iter();
    let mut checks = tokio::task::JoinSet::new();
    let confirm = |(group, host): (String, SshHost)| async move {
        confirms_network_host(&host).await.then_some(group)
    };
    for candidate in candidates.by_ref().take(PARALLEL) {
        checks.spawn(confirm(candidate));
    }
    let mut matched = Vec::new();
    while let Some(outcome) = checks.join_next().await {
        if let Ok(Some(group)) = outcome {
            matched.push(group);
        }
        if let Some(candidate) = candidates.next() {
            checks.spawn(confirm(candidate));
        }
    }
    unique_group(matched)
}

#[cfg(windows)]
fn gateway_identity(index: u32, ip: Ipv4Addr) -> Option<String> {
    use windows::Win32::NetworkManagement::IpHelper::{GetBestRoute, SendARP, MIB_IPFORWARDROW};
    let source = u32::from_ne_bytes(ip.octets());
    let mut route = MIB_IPFORWARDROW::default();
    // SAFETY: the initialized route and aligned ARP buffer match the API output types.
    unsafe {
        if GetBestRoute(u32::from_ne_bytes([8, 8, 8, 8]), Some(source), &mut route) != 0
            || route.dwForwardIfIndex != index
            || route.dwForwardNextHop == 0
        {
            return None;
        }
        let mut bytes = [0u32; 2];
        let mut len = 8;
        if SendARP(
            route.dwForwardNextHop,
            source,
            bytes.as_mut_ptr().cast(),
            &mut len,
        ) != 0
            || len != 6
        {
            return None;
        }
        let [a, b, c, d] = bytes[0].to_ne_bytes();
        let [e, f, ..] = bytes[1].to_ne_bytes();
        let mac = [a, b, c, d, e, f];
        if mac == [0; 6] || mac[0] & 1 != 0 {
            return None;
        }
        let gateway = Ipv4Addr::from(route.dwForwardNextHop.to_ne_bytes());
        Some(format!(
            "gateway:{gateway}:{}",
            ssh_dash_core::format_mac(mac)
        ))
    }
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
        let mut detected: Option<LocalNetwork> = None;
        loop {
            let mut item = [None];
            let mut count = 0;
            connections.Next(&mut item, Some(&mut count)).ok()?;
            if count == 0 {
                if let Some(current) = &mut detected {
                    current.gateway = gateway_identity(index, ip);
                }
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
                gateway: None,
            };
            if detected.as_ref().is_some_and(|prior| prior != &current) {
                return None;
            }
            detected = Some(current);
        }
    }
}

#[test]
fn confirms_only_a_single_saved_group() {
    assert_eq!(
        unique_group(["Azienda".into(), "Azienda".into()]),
        Some("Azienda".into())
    );
    assert_eq!(unique_group(["Azienda".into(), "Casa".into()]), None);
    assert_eq!(unique_group([]), None);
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
