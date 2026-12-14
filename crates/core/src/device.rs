use serde::{Deserialize, Serialize};

use crate::config::SshHost;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Pc,
    Laptop,
    Server,
    Tv,
    Phone,
    Tablet,
    Router,
    Camera,
    Iot,
}

impl DeviceKind {
    pub const ALL: &'static [DeviceKind] = &[
        Self::Tv,
        Self::Pc,
        Self::Laptop,
        Self::Server,
        Self::Phone,
        Self::Tablet,
        Self::Router,
        Self::Camera,
        Self::Iot,
    ];

    pub fn icon_path(self) -> &'static str {
        match self {
            Self::Tv => "icons/tv.svg",
            Self::Pc => "icons/monitor.svg",
            Self::Laptop => "icons/laptop.svg",
            Self::Server => "icons/server.svg",
            Self::Phone => "icons/smartphone.svg",
            Self::Tablet => "icons/tablet.svg",
            Self::Router => "icons/router.svg",
            Self::Camera => "icons/cctv.svg",
            Self::Iot => "icons/cpu.svg",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tv => "TV / Box",
            Self::Pc => "PC",
            Self::Laptop => "Laptop",
            Self::Server => "Server",
            Self::Phone => "Telefono",
            Self::Tablet => "Tablet",
            Self::Router => "Router",
            Self::Camera => "Cam / NVR",
            Self::Iot => "IoT",
        }
    }
}

fn contains_any_keyword(haystack: &str, exact_tokens: &[&str], substrings: &[&str]) -> bool {
    if substrings.iter().any(|sub| haystack.contains(sub)) {
        return true;
    }
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| exact_tokens.contains(&token))
}

pub fn infer_device_kind(
    host: &SshHost,
    display_name: &str,
    saved: Option<DeviceKind>,
) -> DeviceKind {
    if let Some(kind) = saved {
        return kind;
    }

    let mut combined = String::with_capacity(display_name.len() + host.alias.len() + 32);
    combined.push_str(display_name);
    combined.push(' ');
    combined.push_str(&host.alias);
    for alt in host.alternate_aliases() {
        combined.push(' ');
        combined.push_str(alt);
    }
    let haystack = combined.to_ascii_lowercase();

    if host.is_adb() {
        if contains_any_keyword(&haystack, &["tablet", "ipad", "tab"], &[]) {
            return DeviceKind::Tablet;
        }
        if contains_any_keyword(
            &haystack,
            &["phone", "pixel", "galaxy", "redmi", "oneplus", "cell"],
            &["telefono", "smartphone"],
        ) {
            return DeviceKind::Phone;
        }
        return DeviceKind::Tv;
    }

    if contains_any_keyword(
        &haystack,
        &["tv", "shield"],
        &[
            "firetv",
            "smarttv",
            "chromecast",
            "appletv",
            "tvcam",
            "tvbox",
        ],
    ) {
        return DeviceKind::Tv;
    }
    if contains_any_keyword(
        &haystack,
        &["nvr", "xvr", "dvr", "cam"],
        &["camera", "telecam", "dahua", "hikvision"],
    ) {
        return DeviceKind::Camera;
    }
    if contains_any_keyword(
        &haystack,
        &["router", "gateway", "switch"],
        &[
            "mikrotik", "openwrt", "pfsense", "opnsense", "unifi", "fritz",
        ],
    ) {
        return DeviceKind::Router;
    }
    if contains_any_keyword(
        &haystack,
        &["server", "srv", "nas", "vps"],
        &["synology", "proxmox"],
    ) {
        return DeviceKind::Server;
    }
    if contains_any_keyword(
        &haystack,
        &["rpi", "esp32", "arduino", "iot"],
        &["raspberry", "orangepi"],
    ) {
        return DeviceKind::Iot;
    }
    if contains_any_keyword(
        &haystack,
        &["laptop", "notebook", "portatile"],
        &["macbook", "thinkpad"],
    ) {
        return DeviceKind::Laptop;
    }
    if contains_any_keyword(&haystack, &["tablet", "ipad", "tab"], &[]) {
        return DeviceKind::Tablet;
    }
    if contains_any_keyword(
        &haystack,
        &["phone", "pixel", "galaxy", "redmi", "oneplus"],
        &["telefono", "smartphone"],
    ) {
        return DeviceKind::Phone;
    }

    DeviceKind::Pc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{group_profiles, parse_profile};

    fn ssh_host(alias: &str, alternates: &[&str]) -> SshHost {
        let mut profiles = vec![parse_profile(
            alias,
            &format!(
                "host {alias}\nhostname 192.168.1.10\nuser admin\nport 22\nidentityfile ~/.ssh/id_ed25519\n"
            ),
        )
        .unwrap()];
        for alt in alternates {
            profiles.push(
                parse_profile(
                    alt,
                    &format!(
                        "host {alt}\nhostname 192.168.1.10\nuser admin\nport 22\nidentityfile ~/.ssh/id_ed25519\n"
                    ),
                )
                .unwrap(),
            );
        }
        group_profiles(profiles).into_iter().next().unwrap()
    }

    #[test]
    fn classifies_adb_tv_phone_and_tablet() {
        let tcl = SshHost::adb(
            "adb-192-168-1-155-5555".to_string(),
            "192.168.1.155".to_string(),
            5555,
        );
        assert_eq!(
            infer_device_kind(&tcl, "TvCamPortineria", None),
            DeviceKind::Tv
        );

        let x88 = SshHost::adb(
            "adb-192-168-1-188-5555".to_string(),
            "192.168.1.188".to_string(),
            5555,
        );
        assert_eq!(
            infer_device_kind(&x88, "X88 Pro — Telecamere Garage", None),
            DeviceKind::Tv
        );

        let phone = SshHost::adb(
            "adb-192-168-1-50-5555".to_string(),
            "192.168.1.50".to_string(),
            5555,
        );
        assert_eq!(
            infer_device_kind(&phone, "Pixel 8 Davide", None),
            DeviceKind::Phone
        );
        assert_eq!(
            infer_device_kind(&phone, "Galaxy Tab Reception", None),
            DeviceKind::Tablet
        );
    }

    #[test]
    fn classifies_ssh_devices_and_respects_saved_override() {
        let server = ssh_host("manager360-server", &["reception"]);
        assert_eq!(
            infer_device_kind(&server, "manager360-server", None),
            DeviceKind::Server
        );

        let pc = ssh_host("packardbell", &["desktop-r2cqfa2"]);
        assert_eq!(
            infer_device_kind(&pc, "Giulio Nol360", None),
            DeviceKind::Pc
        );

        let laptop = ssh_host("work-thinkpad", &[]);
        assert_eq!(
            infer_device_kind(&laptop, "work-thinkpad", None),
            DeviceKind::Laptop
        );

        let router = ssh_host("mikrotik-lan", &[]);
        assert_eq!(
            infer_device_kind(&router, "mikrotik-lan", None),
            DeviceKind::Router
        );

        let nvr = ssh_host("dahua-garage", &[]);
        assert_eq!(
            infer_device_kind(&nvr, "NVR Garage", None),
            DeviceKind::Camera
        );

        let iot = ssh_host("rpi-cancello", &[]);
        assert_eq!(
            infer_device_kind(&iot, "Raspberry Cancello", None),
            DeviceKind::Iot
        );

        assert_eq!(
            infer_device_kind(&pc, "Giulio Nol360", Some(DeviceKind::Laptop)),
            DeviceKind::Laptop
        );
    }
}
