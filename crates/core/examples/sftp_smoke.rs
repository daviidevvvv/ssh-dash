use ssh_dash_core::{download_file, list_remote_dir, load_ssh_config};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let wanted = args.get(1).map(String::as_str).unwrap_or("packardbell");
    let hosts = load_ssh_config().expect("lettura ~/.ssh/config");
    let host = hosts
        .iter()
        .find(|h| h.alias.eq_ignore_ascii_case(wanted))
        .unwrap_or_else(|| panic!("host {wanted} non trovato"));
    println!("Host: {} ({})", host.alias, host.ssh_target());
    let listing = list_remote_dir(host, "")
        .await
        .unwrap_or_else(|e| panic!("list_remote_dir fallito: {e}"));
    println!("Home remota: {}", listing.path);
    println!("Elementi: {}", listing.entries.len());
    for entry in listing.entries.iter().take(8) {
        let kind = if entry.is_dir { "DIR " } else { "FILE" };
        println!(
            "  {kind} {:>10}  {}  {}",
            entry.size, entry.modified, entry.name
        );
    }
    let small_file = listing
        .entries
        .iter()
        .find(|e| !e.is_dir && e.size > 0 && e.size < 1_000_000)
        .map(|e| e.path.clone());
    match small_file {
        Some(remote) => {
            let local = std::env::temp_dir().join("ssh-dash-smoke-download.bin");
            let _ = std::fs::remove_file(&local);
            download_file(host, &remote, &local)
                .await
                .unwrap_or_else(|e| panic!("download fallito: {e}"));
            let size = std::fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
            println!(
                "Download OK: {remote} -> {} ({} byte)",
                local.display(),
                size
            );
            let _ = std::fs::remove_file(&local);
        }
        None => println!("Nessun file piccolo da scaricare per il test."),
    }

    // Ciclo completo su un file scratch: upload, download con verifica, delete.
    let scratch_local = std::env::temp_dir().join("ssh-dash-smoke-upload.txt");
    std::fs::write(&scratch_local, "contenuto di prova ssh-dash\n")
        .expect("scrittura file locale di prova");
    let scratch_remote = format!(
        "{}/ssh-dash-smoke-test.txt",
        listing.path.trim_end_matches('/')
    );
    ssh_dash_core::upload_file(host, &scratch_local, &scratch_remote)
        .await
        .unwrap_or_else(|e| panic!("upload fallito: {e}"));
    println!("Upload OK: {} -> {scratch_remote}", scratch_local.display());

    let back_local = std::env::temp_dir().join("ssh-dash-smoke-download.txt");
    let _ = std::fs::remove_file(&back_local);
    ssh_dash_core::download_file(host, &scratch_remote, &back_local)
        .await
        .unwrap_or_else(|e| panic!("download scratch fallito: {e}"));
    let content = std::fs::read_to_string(&back_local).expect("lettura download scratch");
    assert!(
        content.contains("contenuto di prova ssh-dash"),
        "contenuto scaricato diverso: {content}"
    );
    println!("Download scratch OK e contenuto verificato");

    ssh_dash_core::delete_remote(host, &scratch_remote, false)
        .await
        .unwrap_or_else(|e| panic!("delete fallito: {e}"));
    let after = list_remote_dir(host, &listing.path)
        .await
        .unwrap_or_else(|e| panic!("listing post-delete fallito: {e}"));
    assert!(
        after
            .entries
            .iter()
            .all(|e| e.name != "ssh-dash-smoke-test.txt"),
        "il file scratch esiste ancora dopo delete"
    );
    println!("Delete OK: file scratch rimosso dal PC remoto");
    let _ = std::fs::remove_file(&scratch_local);
    let _ = std::fs::remove_file(&back_local);
}
