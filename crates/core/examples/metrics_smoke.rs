use ssh_dash_core::{fetch_metrics, load_ssh_config, run_remote_command};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let wanted = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "packardbell".to_string());
    let hosts = load_ssh_config().expect("lettura ~/.ssh/config");
    let host = hosts
        .iter()
        .find(|h| h.alias.eq_ignore_ascii_case(&wanted))
        .unwrap_or_else(|| panic!("host {wanted} non trovato"));
    let out = run_remote_command(host, "hostname")
        .await
        .expect("exec hostname");
    println!(
        "hostname exec: success={} text={:?}",
        out.success,
        out.text.trim()
    );
    let m = fetch_metrics(host).await.expect("fetch_metrics");
    println!("hostname: {}", m.hostname);
    println!("os:       {}", m.os);
    println!("uptime:   {}", m.uptime);
    println!("cpu:      {}", m.cpu);
    println!("memory:   {}", m.memory);
    println!("disk:     {}", m.disk);
}
