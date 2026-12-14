pub mod config;
pub mod device;
pub mod discovery;
pub mod keys;
pub mod probe;
pub mod remote;
pub mod sftp;
pub mod state;
pub mod wol;

pub use config::{
    home_dir, load_ssh_config, parse_ssh_aliases, ssh_client, ssh_config_path, HostTransport,
    SshHost,
};
pub use device::{infer_device_kind, DeviceKind};
pub use discovery::{
    discover_ssh_hosts, discover_ssh_hosts_on_ports, discovery_ports, import_discovered_host,
    known_host_entries, local_ipv4, parse_known_hosts, probe_adb_endpoint, probe_ssh_endpoint,
    subnet_base, DiscoveredHost, ImportedHost, SshEndpoint,
};
pub use keys::{
    generate_key, install_public_key, load_local_keys, unix_install_command, validate_public_key,
    KeyInfo,
};
pub use probe::{confirms_network_host, ping_host, probe_host, HostStatus, ProbeResult};
pub use remote::{
    fetch_metrics, run_remote_command, run_remote_command_timeout, ssh_shell_command,
    truncate_chars, RemoteCommandOutput, RemoteMetrics,
};
pub use sftp::{
    delete_remote, download_file, join_remote, list_remote_dir, make_remote_dir, parent_remote,
    read_remote_text, remote_home, upload_file, RemoteEntry, RemoteListing,
};
pub use state::{
    state_path, AdbHostDef, Favorite, HostPreferences, PersistedState, StateStore, TunnelDef,
    WakeDestination,
};
pub use wol::{format_mac, mac_for_ip, magic_packet, parse_mac, wake_on_lan};
