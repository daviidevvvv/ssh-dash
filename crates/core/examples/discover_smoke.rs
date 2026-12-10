use ssh_dash_core::{discover_ssh_hosts, known_host_entries, local_ipv4, subnet_base};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!("known_hosts: {:?}", known_host_entries());
    let Some(ip) = local_ipv4() else {
        println!("IP locale non determinabile");
        return;
    };
    println!("IP locale: {ip} rete: {}", subnet_base(ip));
    let found = discover_ssh_hosts(subnet_base(ip)).await;
    println!("Host SSH trovati: {}", found.len());
    for host in &found {
        println!("  {} {}", host.endpoint.label(), host.banner);
    }
}
