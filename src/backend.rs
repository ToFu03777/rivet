//! IMAP im Hintergrund. Zwei Threads mit je eigener Verbindung:
//!  * Worker: führt Befehle der Oberfläche aus (Ordner, Liste, Nachricht, Löschen …)
//!  * Push:   wartet per IMAP IDLE auf neue Mails im Posteingang (Fallback: Abfrage)
//! Verbindungsfehler führen zu automatischem Neuaufbau; die Oberfläche blockiert nie.

use crate::config::{Config, Server};
use crate::mime::{self, Message};
use anyhow::{anyhow, bail, Context, Result};
use imap::extensions::idle::{SetReadTimeout, WaitOutcome};
use imap::types::{Flag, NameAttribute};
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::{
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_RENEW: Duration = Duration::from_secs(9 * 60);
pub const INBOX: &str = "INBOX";

// ---------- TLS-Stream mit festem Lese-Timeout ----------

pub enum Tls {
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    #[cfg(feature = "testing")]
    Plain(TcpStream),
}

impl Tls {
    fn sock(&self) -> &TcpStream {
        match self {
            Tls::Tls(s) => &s.sock,
            #[cfg(feature = "testing")]
            Tls::Plain(s) => s,
        }
    }
}

impl Read for Tls {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Tls::Tls(s) => s.read(buf),
            #[cfg(feature = "testing")]
            Tls::Plain(s) => s.read(buf),
        }
    }
}
impl Write for Tls {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Tls::Tls(s) => s.write(buf),
            #[cfg(feature = "testing")]
            Tls::Plain(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Tls::Tls(s) => s.flush(),
            #[cfg(feature = "testing")]
            Tls::Plain(s) => s.flush(),
        }
    }
}
impl SetReadTimeout for Tls {
    fn set_read_timeout(&mut self, t: Option<Duration>) -> imap::error::Result<()> {
        // imap setzt nach IDLE "None" – wir behalten dann unser Standard-Timeout,
        // damit eine hängende Verbindung nie den Thread blockiert.
        self.sock().set_read_timeout(Some(t.unwrap_or(TIMEOUT))).map_err(imap::error::Error::Io)
    }
}

type Session = imap::Session<Tls>;

// ---------- Nachrichten zwischen Oberfläche und Hintergrund ----------

pub enum Cmd {
    Folders,
    Open(String),
    Refresh(String),
    Body(String, u32),
    Delete(String, u32),
    SetSeen(String, u32, bool),
    /// Flags mehrerer Nachrichten ändern, z. B. "+FLAGS.SILENT (\\Seen)"
    Store(String, Vec<u32>, String),
    /// Nachrichten in einen anderen Ordner verschieben
    Move(String, Vec<u32>, String),
    /// Nachrichten in den Papierkorb (ohne Neuladen dazwischen)
    DeleteMany(String, Vec<u32>),
    AppendSent(Vec<u8>),
    Quit,
}

#[derive(Clone)]
pub struct Folder {
    pub name: String,
    pub display: String,
    pub role: Role,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    Other,
}

pub enum Ev {
    Online,
    Folders(Vec<Folder>),
    Headers { folder: String, items: Vec<Header> },
    Body { folder: String, uid: u32, msg: Box<Message> },
    NewMail(Vec<Header>),
    Push(bool),
    Status(String),
    Error(String),
    Sent(u64),
    SendFailed(u64, String),
    Picked(Option<u64>, Vec<std::path::PathBuf>),
    /// None = Anmeldung erfolgreich
    LoginTest(Option<String>),
    /// Ergebnis der automatischen Einrichtung (für Adresse, Ergebnis)
    Autoconfig(String, std::result::Result<crate::autoconfig::Found, String>),
}

#[derive(Clone)]
pub struct Header {
    /// Konto (Position in der Kontenliste; von der Oberfläche gesetzt)
    pub acc: usize,
    pub uid: u32,
    pub seen: bool,
    pub flagged: bool,
    pub attachment: bool,
    pub from: String,
    pub from_email: String,
    pub subject: String,
    pub date: String,
    pub ts: i64,
    pub to: String,
    pub reply_to: String,
    pub message_id: String,
    pub references: String,
    pub automated: bool,
}

/// Ereignisse, die keinem Konto gehören (Dateidialoge, Versand-Ergebnis …)
pub const GLOBAL: usize = usize::MAX;

/// Sender für Ereignisse, der die Oberfläche zum Neuzeichnen weckt.
/// Jedes Ereignis trägt das Konto, von dem es stammt.
#[derive(Clone)]
pub struct Sink {
    tx: Sender<(usize, Ev)>,
    acc: usize,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Sink {
    pub fn new(tx: Sender<(usize, Ev)>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Sink { tx, acc: GLOBAL, wake }
    }
    pub fn for_acc(&self, acc: usize) -> Sink {
        Sink { acc, ..self.clone() }
    }
    pub fn send(&self, ev: Ev) {
        let _ = self.tx.send((self.acc, ev));
        (self.wake)();
    }
}

fn ie(e: imap::error::Error) -> anyhow::Error {
    anyhow!("IMAP: {e}")
}

pub struct Backend {
    pub cmd: Sender<Cmd>,
    stop: Arc<AtomicBool>,
}

impl Backend {
    pub fn start(cfg: Arc<Config>, pass: String, sink: Sink) -> Backend {
        let (ctx, crx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let w = Worker {
            cfg: cfg.clone(),
            pass: pass.clone(),
            sink: sink.clone(),
            sess: None,
            selected: None,
            last: None,
            sent: None,
            trash: None,
        };
        thread::Builder::new()
            .name("imap".into())
            .spawn(move || w.run(crx))
            .expect("IMAP-Thread");
        let st = stop.clone();
        thread::Builder::new()
            .name("imap-push".into())
            .spawn(move || push_loop(cfg, pass, sink, st))
            .expect("Push-Thread");
        Backend { cmd: ctx, stop }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.cmd.send(Cmd::Quit);
    }
}

// ---------- Worker ----------

struct Worker {
    cfg: Arc<Config>,
    pass: String,
    sink: Sink,
    sess: Option<Session>,
    selected: Option<String>,
    last: Option<(String, u32, Option<u32>)>,
    sent: Option<String>,
    trash: Option<String>,
}

impl Worker {
    fn run(mut self, rx: Receiver<Cmd>) {
        let poll = Duration::from_secs(self.cfg.poll_seconds.max(15));
        let mut watch: Option<String> = None;
        loop {
            let cmd = match rx.recv_timeout(poll) {
                Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(c) => c,
                Err(RecvTimeoutError::Timeout) => match &watch {
                    // Abgleich des offenen Ordners (Flags, gelöschte Mails); hält die Verbindung frisch
                    Some(f) => Cmd::Refresh(f.clone()),
                    None => continue,
                },
            };
            if let Cmd::Open(f) = &cmd {
                watch = Some(f.clone());
            }
            let quiet_poll = matches!(&cmd, Cmd::Refresh(_));
            let mut res = self.exec(&cmd, quiet_poll);
            if res.is_err() && !matches!(cmd, Cmd::AppendSent(..)) {
                self.sess = None;
                res = self.exec(&cmd, quiet_poll);
            }
            if let Err(e) = res {
                self.sess = None;
                self.sink.send(Ev::Error(format!("{e:#}")));
            }
        }
        if let Some(mut s) = self.sess.take() {
            let _ = s.logout();
        }
    }

    fn session(&mut self) -> Result<&mut Session> {
        if self.sess.is_none() {
            self.sink.send(Ev::Status(format!("Verbinde mit {} …", self.cfg.imap.host)));
            self.sess = Some(connect(&self.cfg.imap, &self.pass)?);
            self.selected = None;
            self.last = None;
            self.sink.send(Ev::Online);
        }
        Ok(self.sess.as_mut().expect("Session vorhanden"))
    }

    fn select(&mut self, f: &str) -> Result<imap::types::Mailbox> {
        let mb = self.session()?.select(f).map_err(ie)?;
        self.selected = Some(f.to_string());
        Ok(mb)
    }

    fn ensure_selected(&mut self, f: &str) -> Result<()> {
        if self.sess.is_none() || self.selected.as_deref() != Some(f) {
            self.select(f)?;
        }
        Ok(())
    }

    fn exec(&mut self, cmd: &Cmd, only_if_changed: bool) -> Result<()> {
        match cmd {
            Cmd::Folders => {
                let names = self.session()?.list(Some(""), Some("*")).map_err(ie)?;
                let mut v: Vec<Folder> = names
                    .iter()
                    .filter(|n| !n.attributes().iter().any(|a| matches!(a, NameAttribute::NoSelect)))
                    .map(|n| {
                        let attrs: Vec<String> = n
                            .attributes()
                            .iter()
                            .filter_map(|a| match a {
                                NameAttribute::Custom(c) => Some(c.to_ascii_lowercase()),
                                _ => None,
                            })
                            .collect();
                        let name = n.name().to_string();
                        let display = mime::decode_utf7(&name);
                        Folder { role: role_of(&name, &display, &attrs), name, display }
                    })
                    .collect();
                v.sort_by_key(|f| (f.role as u8, f.display.to_lowercase()));
                if self.sent.is_none() {
                    self.sent = v.iter().find(|f| f.role == Role::Sent).map(|f| f.name.clone());
                }
                if self.trash.is_none() {
                    self.trash = v.iter().find(|f| f.role == Role::Trash).map(|f| f.name.clone());
                }
                self.sink.send(Ev::Folders(v));
            }
            Cmd::Open(f) => self.headers(f, false)?,
            Cmd::Refresh(f) => self.headers(f, only_if_changed)?,
            Cmd::Body(f, uid) => {
                self.ensure_selected(f)?;
                let s = self.session()?;
                let u = uid.to_string();
                let fetches = s.uid_fetch(u.as_str(), "BODY.PEEK[]").map_err(ie)?;
                let raw = fetches
                    .iter()
                    .find_map(|x| x.body().map(|b| b.to_vec()))
                    .context("Nachricht nicht (mehr) vorhanden")?;
                drop(fetches);
                s.uid_store(u.as_str(), "+FLAGS.SILENT (\\Seen)").map_err(ie)?;
                let msg = Box::new(mime::parse(&raw));
                self.sink.send(Ev::Body { folder: f.clone(), uid: *uid, msg });
            }
            Cmd::SetSeen(f, uid, seen) => {
                self.ensure_selected(f)?;
                let op = if *seen { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
                self.session()?.uid_store(uid.to_string().as_str(), op).map_err(ie)?;
            }
            Cmd::Store(f, uids, op) => {
                if uids.is_empty() {
                    return Ok(());
                }
                self.ensure_selected(f)?;
                self.session()?.uid_store(uid_set(uids).as_str(), op.as_str()).map_err(ie)?;
                self.headers(f, false)?;
            }
            Cmd::Move(f, uids, target) => {
                if uids.is_empty() || f == target {
                    return Ok(());
                }
                self.ensure_selected(f)?;
                let set = uid_set(uids);
                let s = self.session()?;
                if s.uid_mv(set.as_str(), target.as_str()).is_err() {
                    // Server ohne MOVE: kopieren, löschen
                    s.uid_copy(set.as_str(), target.as_str()).map_err(ie)?;
                    s.uid_store(set.as_str(), "+FLAGS.SILENT (\\Deleted)").map_err(ie)?;
                    s.expunge().map_err(ie)?;
                }
                self.headers(f, false)?;
            }
            Cmd::DeleteMany(f, uids) => {
                if uids.is_empty() {
                    return Ok(());
                }
                self.ensure_selected(f)?;
                let trash = self.cfg.trash_folder.clone().or_else(|| self.trash.clone()).filter(|t| t != f);
                let set = uid_set(uids);
                let s = self.session()?;
                if let Some(t) = trash {
                    s.uid_copy(set.as_str(), t.as_str()).map_err(ie)?;
                }
                s.uid_store(set.as_str(), "+FLAGS.SILENT (\\Deleted)").map_err(ie)?;
                s.expunge().map_err(ie)?;
                self.headers(f, false)?;
            }
            Cmd::Delete(f, uid) => {
                self.ensure_selected(f)?;
                let trash = self.cfg.trash_folder.clone().or_else(|| self.trash.clone()).filter(|t| t != f);
                let s = self.session()?;
                let u = uid.to_string();
                if let Some(t) = trash {
                    s.uid_copy(u.as_str(), t.as_str()).map_err(ie)?;
                }
                s.uid_store(u.as_str(), "+FLAGS.SILENT (\\Deleted)").map_err(ie)?;
                s.expunge().map_err(ie)?;
                self.headers(f, false)?;
            }
            Cmd::AppendSent(bytes) => {
                if let Some(f) = self.cfg.sent_folder.clone().or_else(|| self.sent.clone()) {
                    self.session()?
                        .append_with_flags(f.as_str(), &bytes[..], &[Flag::Seen])
                        .map_err(ie)?;
                }
            }
            Cmd::Quit => {}
        }
        Ok(())
    }

    fn headers(&mut self, folder: &str, only_if_changed: bool) -> Result<()> {
        let limit = self.cfg.fetch_limit.max(1);
        let mb = self.select(folder)?;
        let key = (folder.to_string(), mb.exists, mb.uid_next);
        if only_if_changed && self.last.as_ref() == Some(&key) {
            return Ok(());
        }
        let mut items = Vec::new();
        if mb.exists > 0 {
            let start = mb.exists.saturating_sub(limit - 1).max(1);
            let fetches = self
                .session()?
                .fetch(format!("{start}:{}", mb.exists), "(UID FLAGS RFC822.HEADER)")
                .map_err(ie)?;
            items.reserve(fetches.len());
            for f in fetches.iter() {
                if let Some(h) = to_header(f) {
                    items.push(h);
                }
            }
        }
        items.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
        self.last = Some(key);
        self.sink.send(Ev::Headers { folder: folder.to_string(), items });
        Ok(())
    }
}

fn uid_set(uids: &[u32]) -> String {
    uids.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",")
}

fn to_header(f: &imap::types::Fetch) -> Option<Header> {
    let uid = f.uid?;
    let flags = f.flags();
    let s = mime::summary(f.header().unwrap_or(b""));
    Some(Header {
        acc: 0,
        uid,
        seen: flags.iter().any(|x| matches!(x, Flag::Seen)),
        flagged: flags.iter().any(|x| matches!(x, Flag::Flagged)),
        attachment: s.attachment,
        from: s.from,
        from_email: s.from_email,
        subject: s.subject,
        date: s.date,
        ts: s.ts,
        to: s.to,
        reply_to: s.reply_to,
        message_id: s.message_id,
        references: s.references,
        automated: s.automated,
    })
}

fn role_of(name: &str, display: &str, attrs: &[String]) -> Role {
    let has = |a: &str| attrs.iter().any(|x| x == a);
    if name.eq_ignore_ascii_case(INBOX) {
        return Role::Inbox;
    }
    if has("\\sent") {
        return Role::Sent;
    }
    if has("\\drafts") {
        return Role::Drafts;
    }
    if has("\\trash") {
        return Role::Trash;
    }
    if has("\\junk") {
        return Role::Junk;
    }
    if has("\\archive") || has("\\all") {
        return Role::Archive;
    }
    let leaf = display.rsplit(['/', '.']).next().unwrap_or(display).to_lowercase();
    match leaf.as_str() {
        "sent" | "sent items" | "sent messages" | "gesendet" | "gesendete elemente" | "gesendete objekte" => Role::Sent,
        "drafts" | "entwürfe" | "entwurf" => Role::Drafts,
        "trash" | "deleted" | "deleted items" | "deleted messages" | "papierkorb" | "gelöscht" | "gelöschte elemente" => {
            Role::Trash
        }
        "junk" | "spam" | "junk-e-mail" | "junk e-mail" => Role::Junk,
        "archive" | "archiv" | "all mail" | "alle nachrichten" => Role::Archive,
        _ => Role::Other,
    }
}

// ---------- Push (IMAP IDLE) ----------

fn push_loop(cfg: Arc<Config>, pass: String, sink: Sink, stop: Arc<AtomicBool>) {
    let mut backoff = 5u64;
    while !stop.load(Ordering::Relaxed) {
        match push_session(&cfg, &pass, &sink, &stop) {
            Ok(()) => return,
            Err(_) => {
                sink.send(Ev::Push(false));
                // Wartezeit wächst bis 5 Minuten, abbrechbar
                for _ in 0..backoff {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_secs(1));
                }
                backoff = (backoff * 2).min(300);
            }
        }
    }
}

fn push_session(cfg: &Config, pass: &str, sink: &Sink, stop: &AtomicBool) -> Result<()> {
    let mut s = connect(&cfg.imap, pass)?;
    let idle_ok = s
        .capabilities()
        .map(|c| c.has_str("IDLE"))
        .unwrap_or(false);
    let mb = s.examine(INBOX).map_err(ie)?;
    let mut next = match mb.uid_next {
        Some(n) => n,
        None => newest_uid(&mut s)?.map(|u| u + 1).unwrap_or(1),
    };
    sink.send(Ev::Push(true));
    while !stop.load(Ordering::Relaxed) {
        if idle_ok {
            let mut h = s.idle().map_err(ie)?;
            h.set_keepalive(IDLE_RENEW);
            match h.wait_with_timeout(IDLE_RENEW).map_err(ie)? {
                WaitOutcome::TimedOut => {
                    s.noop().map_err(ie)?;
                    continue;
                }
                WaitOutcome::MailboxChanged => {}
            }
        } else {
            for _ in 0..cfg.poll_seconds.max(15) {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                thread::sleep(Duration::from_secs(1));
            }
            s.noop().map_err(ie)?;
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // "N:*" liefert immer mindestens die letzte Mail – daher nach UID filtern
        let fetches = s
            .uid_fetch(format!("{next}:*"), "(UID FLAGS RFC822.HEADER)")
            .map_err(ie)?;
        let mut new: Vec<Header> = fetches.iter().filter_map(to_header).filter(|h| h.uid >= next).collect();
        drop(fetches);
        if let Some(max) = new.iter().map(|h| h.uid).max() {
            next = max + 1;
        }
        new.retain(|h| !h.seen);
        // Auch bei Löschungen/Flag-Änderungen melden (leere Liste = nur aktualisieren)
        sink.send(Ev::NewMail(new));
    }
    let _ = s.logout();
    Ok(())
}

fn newest_uid(s: &mut Session) -> Result<Option<u32>> {
    let f = s.fetch("*", "UID").map_err(ie)?;
    Ok(f.iter().filter_map(|x| x.uid).max())
}

// ---------- Verbindung ----------

pub fn connect(srv: &Server, pass: &str) -> Result<Session> {
    let port = srv.port.unwrap_or(993);
    let addrs = (srv.host.as_str(), port)
        .to_socket_addrs()
        .with_context(|| format!("DNS-Auflösung von {} fehlgeschlagen", srv.host))?;
    let mut last_err = None;
    let mut tcp = None;
    for a in addrs {
        match TcpStream::connect_timeout(&a, TIMEOUT) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let Some(tcp) = tcp else {
        bail!(
            "Verbindung zu {}:{} fehlgeschlagen: {}",
            srv.host,
            port,
            last_err.map(|e| e.to_string()).unwrap_or_else(|| "keine Adresse".into())
        );
    };
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;
    let stream = if test_plain(&srv.host) {
        #[cfg(feature = "testing")]
        {
            Tls::Plain(tcp)
        }
        #[cfg(not(feature = "testing"))]
        unreachable!()
    } else {
        let name = ServerName::try_from(srv.host.clone()).context("Ungültiger Hostname")?;
        let conn = ClientConnection::new(tls_config(), name).context("TLS")?;
        Tls::Tls(Box::new(StreamOwned::new(conn, tcp)))
    };
    let mut client = imap::Client::new(stream);
    client.read_greeting().map_err(ie)?;
    client
        .login(&srv.user, pass)
        .map_err(|(e, _)| anyhow!("IMAP-Login fehlgeschlagen: {e}"))
}

/// Nur im Test-Build: unverschlüsselt zu 127.0.0.1, wenn RIVET_TEST_PLAIN=1 gesetzt ist.
pub fn test_plain(host: &str) -> bool {
    cfg!(feature = "testing") && host == "127.0.0.1" && std::env::var("RIVET_TEST_PLAIN").as_deref() == Ok("1")
}

fn tls_config() -> Arc<ClientConfig> {
    use std::sync::OnceLock;
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        // Einziger aktivierter Krypto-Provider ist ring → builder() wählt ihn automatisch.
        Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth())
    })
    .clone()
}

/// Verbindungstest für den Einrichtungsdialog.
pub fn test_login(cfg: &Config, pass: &str) -> Result<()> {
    let mut s = connect(&cfg.imap, pass)?;
    let _ = s.logout();
    Ok(())
}
