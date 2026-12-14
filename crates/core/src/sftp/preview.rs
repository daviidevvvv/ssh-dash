use std::io;
use std::process::Stdio;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;

use crate::config::{ssh_client, SshHost};

const MAX_PREVIEW: usize = 64 * 1024;
const MAX_READ: usize = 32 * 1024;
const MAX_PACKET: usize = 128 * 1024;

// SFTP v3. Usiamo il sottosistema SSH esistente per leggere solo il prefisso.
const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const EOF: u32 = 1;

pub async fn read_remote_text(
    host: &SshHost,
    remote_path: &str,
    max_bytes: usize,
) -> Result<String, String> {
    if host.is_adb() {
        let limit = max_bytes.clamp(1, MAX_PREVIEW);
        let text = super::adb_shell_output(
            host,
            &format!("head -c {limit} {}", super::quote_adb_path(remote_path)?),
            super::SFTP_TIMEOUT,
        )
        .await?;
        if text.contains('\0') {
            return Err("file binario: anteprima testuale non disponibile".to_string());
        }
        return Ok(text);
    }
    let run = async {
        let mut ssh = Command::from(ssh_client("ssh", true));
        ssh.args(["-T", "-s", "--", &host.alias, "sftp"])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = ssh.spawn()?;
        let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("canale SFTP non disponibile"));
        };
        let bytes = read_prefix(&mut input, &mut output, remote_path, max_bytes).await?;
        if bytes.contains(&0) {
            return Err(io::Error::other(
                "file binario: anteprima testuale non disponibile",
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    tokio::time::timeout(super::SFTP_TIMEOUT, run)
        .await
        .map_err(|_| "anteprima SFTP: tempo scaduto".to_string())?
        .map_err(|error| error.to_string())
}

async fn read_prefix(
    output: &mut (impl AsyncWrite + Unpin),
    input: &mut (impl AsyncRead + Unpin),
    path: &str,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    send(output, INIT, &3u32.to_be_bytes()).await?;
    let (kind, version) = receive(input).await?;
    if kind != VERSION || number(&version)? != 3 {
        return Err(io::Error::other(
            "versione del sottosistema SFTP non supportata",
        ));
    }
    let mut request = Vec::new();
    push_string(&mut request, path.as_bytes())?;
    request.extend(1u32.to_be_bytes()); // SSH_FXF_READ
    request.extend(0u32.to_be_bytes()); // nessun attributo
    let (kind, response) = exchange(output, input, 1, OPEN, &request).await?;
    let handle = match kind {
        HANDLE => get_string(&response)?.to_vec(),
        STATUS => return Err(status_error(&response)?),
        _ => return Err(protocol_error()),
    };

    let limit = max_bytes.clamp(1, MAX_PREVIEW);
    let mut bytes = Vec::with_capacity(limit);
    let mut id = 2;
    while bytes.len() < limit {
        let remaining = (limit - bytes.len()).min(MAX_READ);
        let mut request = Vec::new();
        push_string(&mut request, &handle)?;
        request.extend((bytes.len() as u64).to_be_bytes());
        request.extend((remaining as u32).to_be_bytes());
        let (kind, response) = exchange(output, input, id, READ, &request).await?;
        id += 1;
        match kind {
            DATA => {
                let payload = get_string(&response)?;
                if payload.is_empty() || payload.len() > remaining {
                    return Err(protocol_error());
                }
                bytes.extend_from_slice(payload);
            }
            STATUS if number(&response)? == EOF => break,
            STATUS => return Err(status_error(&response)?),
            _ => return Err(protocol_error()),
        }
    }

    let mut request = Vec::new();
    push_string(&mut request, &handle)?;
    let (kind, response) = exchange(output, input, id, CLOSE, &request).await?;
    if kind != STATUS {
        return Err(protocol_error());
    }
    if number(&response)? != 0 {
        return Err(status_error(&response)?);
    }
    Ok(bytes)
}

async fn exchange(
    output: &mut (impl AsyncWrite + Unpin),
    input: &mut (impl AsyncRead + Unpin),
    id: u32,
    kind: u8,
    body: &[u8],
) -> io::Result<(u8, Vec<u8>)> {
    let mut request = id.to_be_bytes().to_vec();
    request.extend(body);
    send(output, kind, &request).await?;
    let (kind, response) = receive(input).await?;
    if number(&response)? != id {
        return Err(protocol_error());
    }
    Ok((kind, response[4..].to_vec()))
}

async fn send(output: &mut (impl AsyncWrite + Unpin), kind: u8, body: &[u8]) -> io::Result<()> {
    if body.len() >= MAX_PACKET {
        return Err(protocol_error());
    }
    output.write_u32((body.len() + 1) as u32).await?;
    output.write_u8(kind).await?;
    output.write_all(body).await?;
    output.flush().await
}

async fn receive(input: &mut (impl AsyncRead + Unpin)) -> io::Result<(u8, Vec<u8>)> {
    let size = input.read_u32().await? as usize;
    if !(1..=MAX_PACKET).contains(&size) {
        return Err(protocol_error());
    }
    let kind = input.read_u8().await?;
    let mut body = vec![0; size - 1];
    input.read_exact(&mut body).await?;
    Ok((kind, body))
}

fn push_string(out: &mut Vec<u8>, value: &[u8]) -> io::Result<()> {
    if value.len() >= MAX_PACKET {
        return Err(protocol_error());
    }
    out.extend((value.len() as u32).to_be_bytes());
    out.extend(value);
    Ok(())
}

fn number(bytes: &[u8]) -> io::Result<u32> {
    bytes
        .first_chunk()
        .copied()
        .map(u32::from_be_bytes)
        .ok_or_else(protocol_error)
}

fn get_string(bytes: &[u8]) -> io::Result<&[u8]> {
    let size = number(bytes)? as usize;
    bytes
        .get(4..)
        .and_then(|payload| payload.get(..size))
        .ok_or_else(protocol_error)
}

fn status_error(bytes: &[u8]) -> io::Result<io::Error> {
    let code = number(bytes)?;
    let message = get_string(&bytes[4..]).unwrap_or_default();
    Ok(io::Error::other(format!(
        "SFTP ({code}): {}",
        String::from_utf8_lossy(message)
    )))
}

fn protocol_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "risposta SFTP non valida")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preview_requests_only_the_needed_bytes() {
        let (client, server) = tokio::io::duplex(MAX_PACKET);
        let (mut client_in, mut client_out) = tokio::io::split(client);
        let (mut server_in, mut server_out) = tokio::io::split(server);
        let server = async move {
            assert_eq!(receive(&mut server_in).await.unwrap().0, INIT);
            send(&mut server_out, VERSION, &3u32.to_be_bytes())
                .await
                .unwrap();
            let (kind, open) = receive(&mut server_in).await.unwrap();
            assert_eq!(kind, OPEN);
            assert_eq!(get_string(&open[4..]).unwrap(), b"/example/large.txt");
            let mut handle = 1u32.to_be_bytes().to_vec();
            push_string(&mut handle, b"id").unwrap();
            send(&mut server_out, HANDLE, &handle).await.unwrap();

            let (kind, read) = receive(&mut server_in).await.unwrap();
            assert_eq!(kind, READ);
            assert_eq!(number(&read[18..]).unwrap(), 10);
            let mut data = 2u32.to_be_bytes().to_vec();
            push_string(&mut data, b"0123456789").unwrap();
            send(&mut server_out, DATA, &data).await.unwrap();

            let (kind, close) = receive(&mut server_in).await.unwrap();
            assert_eq!(kind, CLOSE);
            assert_eq!(number(&close).unwrap(), 3);
            send(&mut server_out, STATUS, &[0, 0, 0, 3, 0, 0, 0, 0])
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(
            read_prefix(&mut client_out, &mut client_in, "/example/large.txt", 10),
            server
        );
        assert_eq!(result.unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn oversized_packets_are_rejected_before_allocation() {
        let (mut output, mut input) = tokio::io::duplex(16);
        output.write_u32(MAX_PACKET as u32 + 1).await.unwrap();
        assert_eq!(
            receive(&mut input).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
