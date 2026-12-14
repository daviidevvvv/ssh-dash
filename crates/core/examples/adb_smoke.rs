use ssh_dash_core::{
    delete_remote, download_file, fetch_metrics, format_mac, list_remote_dir, probe_host,
    read_remote_text, run_remote_command, ssh_shell_command, upload_file, HostStatus, SshHost,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let ip = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "192.168.1.188".to_string());
    let alias = format!("adb-{}-5555", ip.replace('.', "-"));
    let host = SshHost::adb(alias, ip.clone(), 5555);
    println!("Host ADB: {} ({})", host.alias, host.adb_serial());
    let probe = probe_host(&host, Duration::from_millis(2500)).await;
    println!(
        "Probe: {} ({}) latenza={:?} mac={}",
        probe.status.label(),
        probe.status.short_label(),
        probe.latency_ms,
        probe.mac.map(format_mac).unwrap_or_else(|| "-".to_string())
    );
    if let Some(detail) = &probe.detail {
        println!("Dettaglio: {detail}");
    }
    if probe.status != HostStatus::Online {
        println!("Device non operativo via ADB (autorizzazione o rete): smoke fermo qui.");
        return;
    }
    let out = run_remote_command(&host, "id; getprop ro.product.model")
        .await
        .expect("exec id/getprop");
    println!(
        "Comando: success={} text={:?}",
        out.success,
        out.text.trim()
    );
    // Sessione interattiva persistente (stesso spawn del Terminale in app).
    {
        let mut child = ssh_shell_command(&host)
            .spawn()
            .unwrap_or_else(|e| panic!("spawn sessione interattiva fallito: {e}"));
        let mut stdin = child.stdin.take().expect("stdin sessione");
        let stdout = child.stdout.take().expect("stdout sessione");
        stdin
            .write_all(b"getprop ro.product.manufacturer\n")
            .await
            .expect("scrittura comando interattivo");
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let mut seen = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_secs(2), lines.next_line()).await {
                Ok(Ok(Some(line))) => {
                    seen.push_str(&line);
                    seen.push('\n');
                    if seen.contains("RockChip") {
                        break;
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => panic!("lettura sessione interattiva fallita: {e}"),
                Err(_) => break,
            }
        }
        let _ = child.start_kill();
        assert!(
            seen.contains("RockChip"),
            "sessione interattiva senza output atteso: {seen:?}"
        );
        println!("Sessione interattiva OK: {seen:?}");
    }
    let m = fetch_metrics(&host).await.expect("fetch_metrics ADB");
    println!("hostname: {}", m.hostname);
    println!("os:       {}", m.os);
    println!("uptime:   {}", m.uptime);
    println!("cpu:      {}", m.cpu);
    println!("memory:   {} ({:?})", m.memory, m.memory_used_pct);
    println!("disk:     {} ({:?})", m.disk, m.disk_used_pct);
    let listing = list_remote_dir(&host, "")
        .await
        .unwrap_or_else(|e| panic!("list_remote_dir fallito: {e}"));
    println!(
        "Listing: {} ({} elementi)",
        listing.path,
        listing.entries.len()
    );
    for entry in listing.entries.iter().take(5) {
        println!(
            "  {} {} {}",
            if entry.is_dir { "DIR " } else { "FILE" },
            entry.size,
            entry.name
        );
    }
    // Ciclo scratch su /sdcard: upload, download con verifica, delete.
    let scratch_local = std::env::temp_dir().join("ssh-dash-adb-smoke.txt");
    std::fs::write(&scratch_local, "contenuto di prova ssh-dash adb\n").expect("scratch locale");
    let scratch_remote = format!(
        "{}/ssh-dash-smoke-test.txt",
        listing.path.trim_end_matches('/')
    );
    upload_file(&host, &scratch_local, &scratch_remote)
        .await
        .unwrap_or_else(|e| panic!("upload fallito: {e}"));
    println!("Upload OK -> {scratch_remote}");
    let back_local = std::env::temp_dir().join("ssh-dash-adb-smoke-back.txt");
    let _ = std::fs::remove_file(&back_local);
    download_file(&host, &scratch_remote, &back_local)
        .await
        .unwrap_or_else(|e| panic!("download fallito: {e}"));
    let content = std::fs::read_to_string(&back_local).expect("lettura download");
    assert!(
        content.contains("contenuto di prova ssh-dash adb"),
        "download diverso: {content}"
    );
    println!("Download OK e contenuto verificato");
    let preview = read_remote_text(&host, &scratch_remote, 65536)
        .await
        .unwrap_or_else(|e| panic!("preview fallita: {e}"));
    assert!(
        preview.contains("contenuto di prova"),
        "preview diversa: {preview}"
    );
    println!("Preview OK: {}", preview.trim());
    delete_remote(&host, &scratch_remote, false)
        .await
        .unwrap_or_else(|e| panic!("delete fallito: {e}"));
    println!("Delete OK: scratch rimosso dal device");
    let _ = std::fs::remove_file(&scratch_local);
    let _ = std::fs::remove_file(&back_local);
}
