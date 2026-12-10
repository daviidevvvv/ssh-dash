use ssh_dash_core::{generate_key, load_local_keys};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let keys = load_local_keys().await.expect("load_local_keys");
    println!("Chiavi locali: {}", keys.len());
    for key in &keys {
        println!(
            "  {} [{}] commento={:?} privata={}",
            key.name,
            key.key_type,
            key.comment,
            key.private_path.is_some()
        );
    }
    let smoke_name = "id_ed25519_ssh-dash-smoke";
    let dir = ssh_dash_core::home_dir().expect("home").join(".ssh");
    let _ = std::fs::remove_file(dir.join(smoke_name));
    let _ = std::fs::remove_file(dir.join(format!("{smoke_name}.pub")));
    let generated = generate_key(smoke_name).await.expect("generate_key");
    println!(
        "Generata: {} fingerprint_prefix={}",
        generated.name,
        generated.fingerprint.chars().take(14).collect::<String>()
    );
    assert!(generated.public_path.is_file());
    std::fs::remove_file(&generated.public_path).ok();
    if let Some(private) = &generated.private_path {
        std::fs::remove_file(private).ok();
    }
    println!("Smoke chiavi OK (file temporanei rimossi)");
}
