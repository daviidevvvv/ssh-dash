<p align="center"><img src="assets/app-icon.png" alt="SSH Dash logo" width="160"></p>

<h1 align="center">SSH Dash</h1>

<p align="center"><strong>Dashboard desktop nativa per i tuoi host SSH</strong><br>
Stato in tempo reale, browser file SFTP, terminale interattivo, metriche, tunnel e gestione chiavi — in un'unica finestra.</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-1.100%2B-dea584?style=flat-square&logo=rust" alt="Rust">
  <img src="https://img.shields.io/badge/GPUI%20Fast-0.1.22-2563eb?style=flat-square" alt="GPUI Fast">
  <img src="https://img.shields.io/badge/Windows-10%2F11-0078d6?style=flat-square&logo=windows" alt="Windows">
  <img src="https://img.shields.io/badge/License-MIT-green?style=flat-square" alt="MIT License">
</p>

Dashboard desktop nativa (Rust + GPUI Fast) per gli host SSH definiti in ~/.ssh/config.

## Cosa fa

- Elenca gli alias espliciti in ~/.ssh/config e risolve i profili con OpenSSH. Gli alias equivalenti condividono una riga e sono visibili in Panoramica. Porte, utenti, chiavi o proxy diversi generano profili distinti.
- Controlla ogni profilo con OpenSSH in modalità batch. Per le connessioni dirette verifica anche la porta TCP e usa il ping quando SSH non risponde. All'avvio seleziona automaticamente il primo profilo online.
- Lista host con stato colorato, riepilogo degli ultimi 60 controlli SSH per profilo (riusciti, falliti e latenza TCP min/media/max delle connessioni riuscite), MAC noto e dettaglio dell'ultimo errore. Refresh automatico ogni 20 secondi e manuale.
- Accendi e collegati usa Wake-on-LAN e attende fino a 90 secondi che SSH risponda. La scheda da aprire è configurabile per ogni PC in Preferiti.
- Notifiche Windows quando un host va giu o torna online, e quando disco (>=90%) o memoria (>=95%) superano la soglia (solo al primo attraversamento).
- Host Android via ADB TCP (porta 5555): box TV/telefoni senza server SSH, controllabili con probe, terminale, metriche e browser file via `adb` (vedi sotto).

## Confronto PC

La scheda **Confronto PC** allinea gli ultimi 60 cicli di controllo di tutti gli host e usa la stessa scala di latenza TCP per ogni grafico. La fascia colorata sotto il grafico mostra gli esiti SSH, compresi i cicli senza dati. Seleziona un PC per aprire i suoi file, il terminale o le metriche dalle schede in alto.

## Reti e gruppi

Su Windows, SSH Dash riconosce il profilo della rete usata dalla route IPv4. Nella scheda **Reti**, sotto **Rete a cui sei collegato**, scegli **Imposta gruppo per questa rete**. Scrivi un nome (per esempio **Casa**) oppure scegli un gruppo esistente, poi premi **Salva rete attuale**. Il gruppo corrente passa in cima alla barra laterale. I PC delle altre reti risultano **Fuori rete**.

In **PC e gruppi**, ogni riga mostra il nome del PC, il suo gruppo e il comando per spostarlo. Con **Sposta tutti** puoi assegnare insieme i PC senza gruppo. Usa **Nuovo gruppo per un’altra rete** per preparare **Azienda** anche da casa. Al cambio di rete SSH Dash riconosce un gruppo anche dal gateway già salvato o da una connessione riuscita a un PC locale del gruppo con chiave host SSH già attendibile. Se il gruppo resta incerto, puoi associarlo da **Rete a cui sei collegato**. Le assegnazioni restano nello stato locale di SSH Dash.

Da **Scopri host**, per gli indirizzi IPv4 rilevati nella sottorete corrente, il modulo propone il gruppo associato alla rete. Scegli utente e chiave e conferma con **Salva host**.

## Alias personalizzati

Con Rinomina puoi dare a ogni PC un nome tuo: viene mostrato ovunque, sempre affiancato dal nome originale da ~/.ssh/config. Salvato in ~/.ssh-dash/state.json insieme a MAC noti, tunnel salvati e dimensione della finestra; ~/.ssh/config non viene mai modificato. Campo vuoto = nome originale.

## Host Android (ADB)

I device Android senza SSH (es. TV box) si aggiungono con **Scopri host**: scansione sulla 5555, poi **Aggiungi ADB** (niente utente o chiave SSH). In alternativa si salvano in `~/.ssh-dash/state.json` nella lista `adb_hosts` (`alias`, `host`, `port`). Compaiono in lista come gli altri host: rinomina, gruppo di rete e MAC funzionano allo stesso modo, con stato dedicato (`adb auth` quando il device chiede l'autorizzazione ADB sullo schermo).

Per un host ADB: probe (`adb connect` + `get-state`), terminale singolo/interattivo (`adb shell`), metriche Android (modello, Android/API, uptime, loadavg, memoria, disco `/data`) e browser file (`adb shell ls`, `pull`/`push`, anteprima testuale) funzionano. Tunnel SSH, installazione chiavi e Wake-on-LAN restano riservati agli host SSH.

Serve `adb` nel PATH (Android platform-tools). Se il device mostra «da autorizzare», consenti il debug ADB sul suo schermo: SSH Dash lo rileva da solo al controllo successivo.

## Browser file SFTP

Tab Browser file (Ctrl+B), tramite il client sftp di OpenSSH in modalita batch: navigazione cartelle, Anteprima testuale dei primi 64 KB, Scarica con dialog nativo, Carica file ed Elimina con conferma. Un download interrotto lascia intatto l’eventuale file di destinazione.

## Preferiti per PC

Dal Browser file, **Salva cartella** aggiunge il percorso corrente alla scheda Preferiti del PC. Nella stessa scheda puoi salvare un comando con un nome, caricarlo nel terminale con **Prepara** e scegliere quale scheda aprire dopo il risveglio. Il comando parte quando lo esegui nel terminale.

## Scopri host

**Scopri host** cerca servizi SSH sulle porte 22, 2222 e 22222 e device ADB sulla 5555 nella sottorete IPv4 locale /24 e mostra anche gli indirizzi in known_hosts. Aggiungi fino a otto **Porte extra** separate da virgole e premi **Scansiona rete locale** per controllarle sulla rete. Per un singolo dispositivo usa **Cerca indirizzo** con il suo indirizzo e la porta.

Scegli **Configura** accanto al dispositivo, indica l’utente remoto e seleziona una chiave privata SSH dall’elenco o con **Sfoglia**. Puoi usare le impostazioni predefinite di OpenSSH. **Salva host** genera l’alias da indirizzo e porta, verifica il profilo, crea un backup del config esistente e ricarica la dashboard. La ricerca controlla il servizio SSH. La verifica della chiave host resta affidata a OpenSSH.

## Impostazioni

Lo stato locale viene salvato con sostituzione atomica. Se il file è illeggibile, l’app prova la copia di backup e mostra il risultato del recupero.

Card in fondo alla Panoramica, persistite in state.json: toggle notifiche toast, intervallo di scansione (10/20/60 s) e soglie di avviso disco/memoria (passi da 5%). Le notifiche di cambio stato host hanno un cooldown di 120 secondi per evitare raffiche in caso di flapping.

## Terminale

Tab Terminale, due modalita:

- Comando singolo: eseguye un comando via SSH e mostra l'output (invio o Esegui), con scorciatoie hostname/whoami/pwd/uname.
- Sessione interattiva: avvia una vera shell persistente via SSH (Avvia/Termina sessione); i comandi digitati vanno alla sessione e l'output arriva in streaming riga per riga.

## Metriche live

Tab Metriche: hostname remoto, sistema operativo, uptime umanizzato, carico CPU (load average su Linux, media % su Windows), memoria e disco con percentuali di utilizzo; avvisi visivi sopra soglia. Lettura con un singolo comando ottimizzato per piattaforma (PowerShell -EncodedCommand su Windows, script sh su Linux/Mac).

## Tunnel SSH

Tab Tunnel: tunnel -L (locale) o -R (remoto) con ssh -N e uscita anticipata se la porta è occupata. I tunnel usano il loopback (127.0.0.1) e mostrano lo stato dell’avvio e gli errori di OpenSSH. Le definizioni sono persistite in ~/.ssh-dash/state.json: al riavvio compaiono come salvate (non avviate) con Riavvia/Rimuovi. La chiusura dell’app termina i tunnel attivi gestiti da SSH Dash.

## Chiavi SSH

Tab Chiavi: elenca le coppie in ~/.ssh (tipo, commento, fingerprint SHA256, presenza della privata) con:

- Genera chiave: nuova coppia ed25519 senza passphrase (ssh-keygen), nome configurabile;
- Copia pubblica: chiave pubblica selezionata negli appunti;
- Installa su host: aggiunge la chiave pubblica a authorized_keys dell'host selezionato (Unix: ~/.ssh/authorized_keys; Windows: profilo utente e, per gli amministratori, C:/ProgramData/ssh/administrators_authorized_keys), poi verifica l'accesso SSH.

## Scorciatoie e avvio

- Ctrl+B: Panoramica / Browser file
- Ctrl+R rilegge la configurazione SSH in Panoramica. Nelle schede Browser file e Metriche aggiorna la cartella corrente o i dati mostrati.

~~~powershell
cargo run -p ssh-dash                          # dashboard
cargo run -p ssh-dash -- --files               # browser file subito
cargo run -p ssh-dash -- --tab=terminal --session   # terminale con sessione interattiva
cargo run -p ssh-dash -- --tab=metrics         # oppure keys, tunnels
cargo test -p ssh-dash-core
cargo run -p ssh-dash-core --example sftp_smoke -- packardbell
cargo run -p ssh-dash-core --example metrics_smoke -- packardbell
cargo run -p ssh-dash-core --example discover_smoke
cargo run -p ssh-dash-core --example keys_smoke
~~~

## Struttura

Il tema scuro usa i colori del brand kit. Inter veste la GUI e JetBrains Mono i dati tecnici e il terminale. Le famiglie sono incorporate nell'app e distribuite con le rispettive licenze SIL Open Font License in `assets/fonts/`.

crates/core: parsing config SSH, probe, SFTP batch, esecuzione comandi/metriche, gestione chiavi, WOL, stato persistito (nessuna dipendenza GUI).
crates/app: interfaccia GPUI (gpui-kit 0.13 con feature gpui-fast).

## Aggiornamenti Windows

SSH Dash per Windows x64 controlla le [release pubbliche su GitHub](https://github.com/daviidevvvv/ssh-dash/releases) all’avvio e periodicamente mentre è aperto. Puoi controllare anche con **Verifica aggiornamenti**. Quando esce una versione stabile più recente, **Aggiorna e riavvia** scarica l’EXE, ne controlla il SHA-256 pubblicato da GitHub e lo sostituisce dopo la chiusura dell’app.

Per pubblicare, aggiorna la versione del workspace e crea il tag corrispondente `vX.Y.Z`. Il workflow Windows verifica il tag, esegue i test e pubblica `ssh-dash.exe` e `SHA256SUMS`. Distribuisci l’EXE in una cartella scrivibile dall’utente per consentire l’aggiornamento.

## Prossimi passi

- Avvio automatico dei tunnel salvati all'apertura dell'app (oggi: Riavvia manuale).
- PTY con rendering da terminale reale (oggi: streaming riga per riga della shell).
- Passphrase per le chiavi generate e supporto ssh-agent esplicito in UI.
