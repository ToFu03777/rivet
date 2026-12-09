//! IMAP im Hintergrund. Zwei Threads mit je eigener Verbindung:
//!  * Worker: führt Befehle der Oberfläche aus (Ordner, Liste, Nachricht, Löschen …)
//!  * Push:   wartet per IMAP IDLE auf neue Mails im Posteingang (Fallback: Abfrage)
//! Verbindungsfehler führen zu automatischem Neuaufbau; die Oberfläche blockiert nie.

use crate::config::{Config, Server};
use crate::mime::{self, Message};
use serde::{Deserialize, Serialize};
use anyhow::{anyhow, bail, Context, Result};
use imap::extensions::idle::{SetReadTimeout, WaitOutcome};
use imap::types::{Flag, NameAttribute};
use rustls::{pki_types::ServerName, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc, RwLock,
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
    /// Flags mehrerer Nachrichten ändern, z. B. "+FLAGS.SILENT (\\Seen)"
    Store(String, Vec<u32>, String),
    /// Nachrichten in einen anderen Ordner verschieben
    Move(String, Vec<u32>, String),
    /// Nachrichten in den Papierkorb (ohne Neuladen dazwischen)
    DeleteMany(String, Vec<u32>),
    AppendSent(Vec<u8>),
    /// Ordner anlegen (vollständiger IMAP-Name, schon UTF-7-kodiert)
    CreateFolder(String),
    /// Ordner umbenennen (alt, neu)
    RenameFolder(String, String),
    /// Ordner samt Inhalt löschen
    DeleteFolder(String),
    /// Alle Nachrichten eines Ordners als gelesen (true) oder ungelesen markieren
    MarkAll(String, bool),
    Quit,
}

#[derive(Clone)]
pub struct Folder {
    pub name: String,
    pub display: String,
    pub role: Role,
    /// Trennzeichen für Unterordner ("/" oder "."), vom Server
    pub delim: Option<String>,
    /// Einrückung in der Seitenleiste (0 = Hauptordner); von `tree_order` gesetzt
    pub depth: u8,
}

impl Folder {
    /// Name ohne Oberordner ("INBOX.Rechnungen.2026" → "2026")
    pub fn leaf(&self) -> &str {
        self.delim.as_deref().and_then(|d| self.display.rsplit(d).next()).unwrap_or(&self.display)
    }
}

/// Als Baum ordnen: Systemordner oben (Posteingang, Gesendet …), eigene Ordner direkt unter ihrem
/// Oberordner. Systemordner bleiben immer oben, auch wenn der Server sie unter INBOX führt.
pub fn tree_order(v: Vec<Folder>) -> Vec<Folder> {
    let parent = |f: &Folder| -> Option<usize> {
        if f.role != Role::Other {
            return None;
        }
        let (p, _) = f.name.rsplit_once(f.delim.as_deref()?)?;
        v.iter().position(|o| o.name == p || (o.role == Role::Inbox && p.eq_ignore_ascii_case("INBOX")))
    };
    let parents: Vec<Option<usize>> = v.iter().map(parent).collect();
    let key = |i: usize| (v[i].role as u8, v[i].display.to_lowercase());
    let mut out = Vec::with_capacity(v.len());
    fn emit(i: usize, depth: u8, v: &[Folder], parents: &[Option<usize>], key: &dyn Fn(usize) -> (u8, String), out: &mut Vec<Folder>) {
        out.push(Folder { depth, ..v[i].clone() });
        let mut kids: Vec<usize> = (0..v.len()).filter(|&k| parents[k] == Some(i)).collect();
        kids.sort_by_key(|&k| key(k));
        for k in kids {
            emit(k, depth.saturating_add(1), v, parents, key, out);
        }
    }
    let mut roots: Vec<usize> = (0..v.len()).filter(|&i| parents[i].is_none()).collect();
    roots.sort_by_key(|&i| key(i));
    for r in roots {
        emit(r, 0, &v, &parents, &key, &mut out);
    }
    out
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
    /// `cached`: aus dem Zwischenspeicher (vor dem Abgleich); Regeln laufen erst auf dem Server-Stand
    Headers { folder: String, items: Vec<Header>, cached: bool },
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

/// Suchbegriffe aus „Mailtext enthält“-Regeln (klein geschrieben). Der Server durchsucht damit den
/// Posteingang (IMAP SEARCH BODY), Rivet muss dafür keine Mail herunterladen.
pub static BODY_TERMS: RwLock<Vec<String>> = RwLock::new(Vec::new());

#[derive(Clone, Serialize, Deserialize)]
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
    /// Welche der `BODY_TERMS` im Mailtext vorkommen (nur Posteingang)
    pub body_hits: Vec<String>,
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
            cache: HashMap::new(),
            prefetch: VecDeque::new(),
            warm: VecDeque::new(),
            warmed: false,
            condstore: None,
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
    /// Bereits geladene Kopfzeilen je Ordner (auch auf der Platte): beim Abgleich kommen nur neue Mails
    /// und Flags vom Server – bei CONDSTORE und unverändertem Ordner gar nichts
    cache: HashMap<String, FolderCache>,
    /// Hintergrundarbeit, nur wenn keine Befehle warten: Mailtexte vorladen, Ordner abgleichen
    prefetch: VecDeque<(String, u32)>,
    warm: VecDeque<String>,
    warmed: bool,
    /// Server kann CONDSTORE (None = noch nicht gefragt)
    condstore: Option<bool>,
}

#[derive(Default, Serialize, Deserialize)]
struct FolderCache {
    validity: u32,
    #[serde(default)]
    modseq: u64,
    #[serde(default)]
    exists: u32,
    #[serde(default)]
    uid_next: u32,
    items: HashMap<u32, Header>,
}

/// Stand eines Ordners nach SELECT
#[derive(Debug, PartialEq, Default)]
struct SelInfo {
    exists: u32,
    uid_next: u32,
    validity: u32,
    modseq: Option<u64>,
}

/// Antwort auf `SELECT … (CONDSTORE)` auswerten
fn parse_select(raw: &str) -> SelInfo {
    let num = |key: &str| raw.find(key).and_then(|i| raw[i + key.len()..].split(|c: char| !c.is_ascii_digit()).next()?.parse::<u64>().ok());
    let exists = raw.lines().find_map(|l| l.strip_prefix("* ")?.strip_suffix(" EXISTS").or_else(|| l.strip_prefix("* ")?.trim_end().strip_suffix(" EXISTS"))?.parse().ok());
    SelInfo {
        exists: exists.unwrap_or(0),
        uid_next: num("[UIDNEXT ").unwrap_or(0) as u32,
        validity: num("[UIDVALIDITY ").unwrap_or(0) as u32,
        modseq: num("[HIGHESTMODSEQ "),
    }
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// ~/.cache/rivet/headers/<Konto>/ – Absender, Betreff, Datum; nur für den Nutzer lesbar
fn cache_dir(cfg: &Config) -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("rivet").join("headers").join(hex(&format!("{}@{}", cfg.imap.user, cfg.imap.host))))
}

/// Zwischenspeicher eines entfernten Kontos löschen
pub fn drop_disk_cache(cfg: &Config) {
    if let Some(d) = cache_dir(cfg) {
        let _ = std::fs::remove_dir_all(d);
    }
}

impl Worker {
    fn run(mut self, rx: Receiver<Cmd>) {
        let poll = Duration::from_secs(self.cfg.poll_seconds.max(15));
        let mut watch: Option<String> = None;
        loop {
            let idle = self.prefetch.is_empty() && self.warm.is_empty();
            let next = if idle { rx.recv_timeout(poll) } else { rx.try_recv().map_err(|e| if e == mpsc::TryRecvError::Empty { RecvTimeoutError::Timeout } else { RecvTimeoutError::Disconnected }) };
            let cmd = match next {
                Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(c) => c,
                // nichts zu tun: ein Stück Hintergrundarbeit
                Err(RecvTimeoutError::Timeout) if !idle => {
                    if let Err(e) = self.background_step() {
                        eprintln!("rivet: Hintergrundabgleich abgebrochen: {e:#}");
                        self.prefetch.clear();
                        self.warm.clear();
                        self.sess = None;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => match &watch {
                    // Abgleich des offenen Ordners (Flags, gelöschte Mails); hält die Verbindung frisch
                    Some(f) => Cmd::Refresh(f.clone()),
                    None => continue,
                },
            };
            if let Cmd::Open(f) = &cmd {
                // anderer Ordner: vorgeladene Texte des alten will niemand mehr
                self.prefetch.retain(|(pf, _)| pf == f);
            }
            if let Cmd::Open(f) = &cmd {
                watch = Some(f.clone());
            }
            let quiet_poll = matches!(&cmd, Cmd::Refresh(_));
            let mut res = self.exec(&cmd, quiet_poll);
            // Ordneraktionen nicht wiederholen: könnten schon durchgegangen sein ("existiert bereits")
            if res.is_err() && !matches!(cmd, Cmd::AppendSent(..) | Cmd::CreateFolder(_) | Cmd::RenameFolder(..) | Cmd::DeleteFolder(_)) {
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
            self.condstore = None;
            self.sink.send(Ev::Online);
        }
        Ok(self.sess.as_mut().expect("Session vorhanden"))
    }

    fn select(&mut self, f: &str) -> Result<imap::types::Mailbox> {
        let mb = self.session()?.select(f).map_err(ie)?;
        self.selected = Some(f.to_string());
        Ok(mb)
    }

    /// Manche Server weigern sich, den gerade gewählten Ordner umzubenennen oder zu löschen
    fn leave(&mut self, f: &str) -> Result<()> {
        if self.selected.as_deref() == Some(f) {
            self.select("INBOX")?;
        }
        Ok(())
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
                let v: Vec<Folder> = names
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
                        Folder { role: role_of(&name, &display, &attrs), name, display, delim: n.delimiter().map(String::from), depth: 0 }
                    })
                    .collect();
                let v = tree_order(v);
                if self.sent.is_none() {
                    self.sent = v.iter().find(|f| f.role == Role::Sent).map(|f| f.name.clone());
                }
                if self.trash.is_none() {
                    self.trash = v.iter().find(|f| f.role == Role::Trash).map(|f| f.name.clone());
                }
                // einmal nach dem Start: alle Ordner im Hintergrund abgleichen
                if !self.warmed {
                    self.warmed = true;
                    self.warm = v.iter().filter(|f| !f.name.eq_ignore_ascii_case("INBOX")).map(|f| f.name.clone()).take(40).collect();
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
            Cmd::MarkAll(f, seen) => {
                if self.select(f)?.exists == 0 {
                    return Ok(()); // "1:*" wäre bei leerem Ordner ein Fehler
                }
                let op = if *seen { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
                self.session()?.uid_store("1:*", op).map_err(ie)?;
                self.headers(f, false)?;
            }
            Cmd::CreateFolder(name) => {
                let s = self.session()?;
                s.create(name.as_str()).map_err(ie)?;
                let _ = s.subscribe(name.as_str()); // damit andere Programme ihn auch zeigen
                self.exec(&Cmd::Folders, false)?;
            }
            Cmd::RenameFolder(old, new) => {
                self.leave(old)?;
                let s = self.session()?;
                s.rename(old.as_str(), new.as_str()).map_err(ie)?;
                let _ = s.unsubscribe(old.as_str());
                let _ = s.subscribe(new.as_str());
                self.exec(&Cmd::Folders, false)?;
            }
            Cmd::DeleteFolder(name) => {
                self.leave(name)?;
                let s = self.session()?;
                s.delete(name.as_str()).map_err(ie)?;
                let _ = s.unsubscribe(name.as_str());
                self.exec(&Cmd::Folders, false)?;
            }
            Cmd::Quit => {}
        }
        Ok(())
    }

    fn headers(&mut self, folder: &str, only_if_changed: bool) -> Result<()> {
        self.sync(folder, only_if_changed, true)
    }

    /// Zwischenspeicher eines Ordners: aus dem Speicher, sonst von der Platte
    fn take_cache(&mut self, folder: &str) -> FolderCache {
        if let Some(c) = self.cache.remove(folder) {
            return c;
        }
        cache_dir(&self.cfg)
            .and_then(|d| std::fs::read(d.join(format!("{}.json", hex(folder)))).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn put_cache(&mut self, folder: &str, c: FolderCache) {
        if let Some(d) = cache_dir(&self.cfg) {
            if let Ok(j) = serde_json::to_string(&c) {
                // Verzeichnis nur für den Nutzer: Betreffzeilen und Adressen sind privat
                let _ = std::fs::create_dir_all(&d);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700));
                }
                if let Err(e) = crate::config::write_private(&d.join(format!("{}.json", hex(folder))), &j) {
                    eprintln!("rivet: Zwischenspeicher nicht geschrieben: {e:#}");
                }
            }
        }
        self.cache.insert(folder.to_string(), c);
    }

    /// Ordner wählen; mit CONDSTORE samt Änderungszähler (HIGHESTMODSEQ)
    fn select_info(&mut self, f: &str) -> Result<SelInfo> {
        if self.condstore.is_none() {
            let c = self.session()?.capabilities().map(|c| c.has_str("CONDSTORE")).unwrap_or(false);
            self.condstore = Some(c);
        }
        if self.condstore == Some(true) {
            let q = f.replace('\\', "\\\\").replace('"', "\\\"");
            let raw = self.session()?.run_command_and_read_response(format!("SELECT \"{q}\" (CONDSTORE)")).map_err(ie)?;
            self.selected = Some(f.to_string());
            return Ok(parse_select(&String::from_utf8_lossy(&raw)));
        }
        let mb = self.select(f)?;
        Ok(SelInfo { exists: mb.exists, uid_next: mb.uid_next.unwrap_or(0), validity: mb.uid_validity.unwrap_or(0), modseq: None })
    }

    /// Kopfzeilen abgleichen. `emit`: Ergebnis an die Oberfläche (sonst nur Zwischenspeicher füllen)
    fn sync(&mut self, folder: &str, only_if_changed: bool, emit: bool) -> Result<()> {
        let limit = self.cfg.fetch_limit.max(1);
        let mut cache = self.take_cache(folder);
        // sofort zeigen, was schon bekannt ist – der Abgleich folgt
        if emit && !only_if_changed && !cache.items.is_empty() {
            let mut items: Vec<Header> = cache.items.values().cloned().collect();
            items.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
            self.sink.send(Ev::Headers { folder: folder.to_string(), items, cached: true });
        }
        let st = match self.select_info(folder) {
            Ok(s) => s,
            Err(e) => {
                self.cache.insert(folder.to_string(), cache);
                return Err(e);
            }
        };
        let key = (folder.to_string(), st.exists, Some(st.uid_next).filter(|&n| n > 0));
        let same_modseq = st.modseq.is_none() || st.modseq == Some(cache.modseq);
        if only_if_changed && self.last.as_ref() == Some(&key) && same_modseq {
            self.cache.insert(folder.to_string(), cache);
            return Ok(());
        }
        if cache.validity != st.validity {
            cache = FolderCache { validity: st.validity, ..Default::default() };
        }
        // CONDSTORE: Zähler, Anzahl und nächste UID gleich → am Ordner hat sich nichts geändert
        let unchanged = st.modseq.is_some_and(|m| m == cache.modseq) && cache.exists == st.exists && cache.uid_next == st.uid_next && !cache.items.is_empty();
        let known: std::collections::HashSet<u32> = cache.items.keys().copied().collect();
        let mut items: Vec<Header> = Vec::new();
        if unchanged {
            items = cache.items.values().cloned().collect();
        } else if st.exists > 0 {
            let range = format!("{}:{}", st.exists.saturating_sub(limit - 1).max(1), st.exists);
            if cache.items.is_empty() {
                // erstes Mal: alles in einem Rutsch
                let fetches = self.session()?.fetch(&range, "(UID FLAGS RFC822.HEADER)").map_err(ie)?;
                items.extend(fetches.iter().filter_map(to_header));
            } else {
                // danach: nur Flags (klein) und Kopfzeilen der neuen Mails
                let fetches = self.session()?.fetch(&range, "(UID FLAGS)").map_err(ie)?;
                let flags: Vec<(u32, bool, bool)> = fetches
                    .iter()
                    .filter_map(|f| {
                        let fl = f.flags();
                        Some((f.uid?, fl.iter().any(|x| matches!(x, Flag::Seen)), fl.iter().any(|x| matches!(x, Flag::Flagged))))
                    })
                    .collect();
                drop(fetches);
                let missing: Vec<u32> = flags.iter().map(|f| f.0).filter(|u| !cache.items.contains_key(u)).collect();
                if !missing.is_empty() {
                    let fetches = self.session()?.uid_fetch(uid_set(&missing), "(UID FLAGS RFC822.HEADER)").map_err(ie)?;
                    for h in fetches.iter().filter_map(to_header) {
                        cache.items.insert(h.uid, h);
                    }
                }
                for (uid, seen, flagged) in flags {
                    if let Some(h) = cache.items.get(&uid) {
                        items.push(Header { seen, flagged, ..h.clone() });
                    }
                }
            }
        }
        items.sort_unstable_by(|a, b| b.uid.cmp(&a.uid));
        if folder.eq_ignore_ascii_case("INBOX") && !items.is_empty() {
            for h in &mut items {
                h.body_hits.clear();
            }
            self.body_search(&mut items);
        }
        // neue ungelesene Mails des offenen Ordners: Text vorladen (die neuesten zuerst)
        if emit {
            let fresh: Vec<u32> = items.iter().filter(|h| !h.seen && !known.contains(&h.uid)).map(|h| h.uid).take(15).collect();
            if !fresh.is_empty() {
                let small: Vec<u32> = match self.session()?.uid_fetch(uid_set(&fresh), "(UID RFC822.SIZE)") {
                    Ok(f) => f.iter().filter(|x| x.size.unwrap_or(u32::MAX) <= 1_000_000).filter_map(|x| x.uid).collect(),
                    Err(_) => vec![],
                };
                for uid in fresh.into_iter().filter(|u| small.contains(u)) {
                    self.prefetch.push_back((folder.to_string(), uid));
                }
            }
        }
        // gelöschte/verschobene Mails fallen aus dem Speicher
        cache.items = items.iter().map(|h| (h.uid, h.clone())).collect();
        cache.modseq = st.modseq.unwrap_or(0);
        cache.exists = st.exists;
        cache.uid_next = st.uid_next;
        self.put_cache(folder, cache);
        self.last = Some(key);
        if emit {
            self.sink.send(Ev::Headers { folder: folder.to_string(), items, cached: false });
        }
        Ok(())
    }

    /// Ein Schritt Hintergrundarbeit: erst Mailtexte vorladen, dann Ordner abgleichen
    fn background_step(&mut self) -> Result<()> {
        if let Some((f, uid)) = self.prefetch.pop_front() {
            self.ensure_selected(&f)?;
            let fetches = self.session()?.uid_fetch(uid.to_string(), "BODY.PEEK[]").map_err(ie)?;
            if let Some(raw) = fetches.iter().find_map(|x| x.body().map(|b| b.to_vec())) {
                drop(fetches);
                let msg = Box::new(mime::parse(&raw));
                self.sink.send(Ev::Body { folder: f, uid, msg });
            }
        } else if let Some(f) = self.warm.pop_front() {
            self.sync(&f, false, false)?;
        }
        Ok(())
    }
}

impl Worker {
    /// Regel-Suchbegriffe im Mailtext der geladenen Mails suchen lassen (ein SEARCH je Begriff)
    fn body_search(&mut self, items: &mut [Header]) {
        let terms = BODY_TERMS.read().map(|t| t.clone()).unwrap_or_default();
        let (lo, hi) = (items.iter().map(|h| h.uid).min().unwrap_or(1), items.iter().map(|h| h.uid).max().unwrap_or(1));
        for term in terms {
            // shortcut: Umlaute als quoted string mit CHARSET UTF-8; Server, die das ablehnen, liefern einfach keinen Treffer
            let charset = if term.is_ascii() { "" } else { "CHARSET UTF-8 " };
            let q = format!("{charset}UID {lo}:{hi} BODY \"{}\"", term.replace('\\', "\\\\").replace('"', "\\\""));
            let Ok(sess) = self.session() else { return };
            match sess.uid_search(&q) {
                Ok(hits) => {
                    for h in items.iter_mut().filter(|h| hits.contains(&h.uid)) {
                        h.body_hits.push(term.clone());
                    }
                }
                Err(e) => eprintln!("rivet: Textsuche „{term}“ fehlgeschlagen: {e}"),
            }
        }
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
        body_hits: Vec::new(),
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

/// Ende-zu-Ende gegen GreenMail (unverschlüsselt, nur 127.0.0.1):
/// `docker run -d --rm -p 3143:3143 -e GREENMAIL_OPTS='-Dgreenmail.setup.test.imap -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=test:pw' greenmail/standalone`
/// `RIVET_TEST_PLAIN=1 cargo test --features testing folders_live -- --ignored`
#[cfg(all(test, feature = "testing"))]
mod live {
    use super::*;

    #[test]
    #[ignore]
    fn folders_live() {
        let srv = Server { host: "127.0.0.1".into(), port: Some(3143), user: "test".into(), ..Default::default() };
        let cfg = Arc::new(Config { email: "test@localhost".into(), imap: srv.clone(), fetch_limit: 50, ..Default::default() });
        let (tx, rx) = mpsc::channel();
        let sink = Sink::new(tx, Arc::new(|| {}));
        let mut w = Worker { cfg, pass: "pw".into(), sink, sess: None, selected: None, last: None, sent: None, trash: None, cache: HashMap::new(), prefetch: VecDeque::new(), warm: VecDeque::new(), warmed: true, condstore: None };
        let folders = |w: &mut Worker, rx: &Receiver<(usize, Ev)>| -> Vec<Folder> {
            w.exec(&Cmd::Folders, false).unwrap();
            rx.try_iter().filter_map(|(_, e)| if let Ev::Folders(f) = e { Some(f) } else { None }).last().unwrap()
        };
        let mail = b"From: a@b.de\r\nTo: test@localhost\r\nSubject: Rechnung 42\r\n\r\nHallo\r\n";
        w.session().unwrap().append("INBOX", &mail[..]).unwrap();
        let d = folders(&mut w, &rx).iter().find_map(|f| f.delim.clone()).unwrap_or("/".into());

        // Textsuche für „Mailtext enthält“-Regeln macht der Server
        let news = b"From: Shop <news@shop.de>\r\nTo: test@localhost\r\nSubject: Angebote\r\n\r\nKlicken Sie hier zum Unsubscribe.\r\n";
        w.session().unwrap().append("INBOX", &news[..]).unwrap();
        *BODY_TERMS.write().unwrap() = vec!["unsubscribe".into(), "abmelden".into()];
        w.headers("INBOX", false).unwrap();
        let hs = rx.try_iter().filter_map(|(_, e)| if let Ev::Headers { items, cached: false, .. } = e { Some(items) } else { None }).last().unwrap();
        *BODY_TERMS.write().unwrap() = vec![];
        let hit = |s: &str| hs.iter().find(|h| h.subject == s).unwrap().body_hits.clone();
        assert_eq!(hit("Angebote"), vec!["unsubscribe".to_string()]);
        assert!(hit("Rechnung 42").is_empty());
        let news_uid = hs.iter().find(|h| h.subject == "Angebote").unwrap().uid;
        w.exec(&Cmd::Delete("INBOX".into(), news_uid), false).unwrap();

        let top = mime::encode_utf7("Grüße 2026");
        w.exec(&Cmd::CreateFolder(top.clone()), false).unwrap();
        let sub = format!("{top}{d}{}", mime::encode_utf7("Rechnungen"));
        w.exec(&Cmd::CreateFolder(sub.clone()), false).unwrap();
        let f = folders(&mut w, &rx);
        assert!(f.iter().any(|x| x.display == "Grüße 2026"), "{:?}", f.iter().map(|x| &x.display).collect::<Vec<_>>());
        assert!(f.iter().any(|x| x.name == sub));

        // Mail aus dem Posteingang einsortieren
        w.headers("INBOX", false).unwrap();
        let uid = rx.try_iter().find_map(|(_, e)| if let Ev::Headers { items, cached: false, .. } = e { items.first().map(|h| h.uid) } else { None }).unwrap();
        w.exec(&Cmd::Move("INBOX".into(), vec![uid], sub.clone()), false).unwrap();
        w.headers(&sub, false).unwrap();
        let moved = rx.try_iter().find_map(|(_, e)| if let Ev::Headers { folder, items, cached: false } = e { (folder == sub).then_some(items) } else { None }).unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].subject, "Rechnung 42");

        // ganzen Ordner als gelesen bzw. ungelesen markieren (auch leer ohne Fehler)
        w.exec(&Cmd::MarkAll(sub.clone(), true), false).unwrap();
        w.exec(&Cmd::MarkAll(top.clone(), true), false).unwrap();
        let seen = |w: &mut Worker, rx: &Receiver<(usize, Ev)>| {
            w.headers(&sub, false).unwrap();
            rx.try_iter().filter_map(|(_, e)| if let Ev::Headers { folder, items, cached: false } = e { (folder == sub).then_some(items) } else { None }).last().unwrap()[0].seen
        };
        assert!(seen(&mut w, &rx));
        w.exec(&Cmd::MarkAll(sub.clone(), false), false).unwrap();
        assert!(!seen(&mut w, &rx));

        let renamed = mime::encode_utf7("Belege");
        w.exec(&Cmd::RenameFolder(top.clone(), renamed.clone()), false).unwrap();
        let f = folders(&mut w, &rx);
        assert!(f.iter().any(|x| x.name == renamed) && !f.iter().any(|x| x.name == top));

        w.exec(&Cmd::DeleteFolder(format!("{renamed}{d}Rechnungen")), false).unwrap();
        w.exec(&Cmd::DeleteFolder(renamed.clone()), false).unwrap();
        let f = folders(&mut w, &rx);
        assert!(!f.iter().any(|x| x.name.starts_with(&renamed)));
    }
}

#[cfg(test)]
mod select_tests {
    use super::*;

    #[test]
    fn parses_condstore_select() {
        let raw = "* FLAGS (\\Seen)\r\n* 42 EXISTS\r\n* 0 RECENT\r\n* OK [UIDVALIDITY 1700000000] UIDs valid\r\n* OK [UIDNEXT 77] Predicted next UID\r\n* OK [HIGHESTMODSEQ 9123] Highest\r\n";
        assert_eq!(parse_select(raw), SelInfo { exists: 42, uid_next: 77, validity: 1700000000, modseq: Some(9123) });
        let no = "* 0 EXISTS\r\n* OK [UIDVALIDITY 5] x\r\n* OK [NOMODSEQ] Sorry\r\n";
        assert_eq!(parse_select(no).modseq, None);
    }
}

#[cfg(test)]
mod tree_tests {
    use super::*;

    #[test]
    fn subfolders_follow_their_parent() {
        let f = |name: &str, role| Folder { name: name.into(), display: name.into(), role, delim: Some(".".into()), depth: 0 };
        let v = vec![
            f("Rechnungen.2026", Role::Other),
            f("INBOX.Sent", Role::Sent),
            f("Archive.2025", Role::Other),
            f("INBOX", Role::Inbox),
            f("INBOX.Familie", Role::Other),
            f("Archive", Role::Archive),
            f("Rechnungen", Role::Other),
            f("INBOX.Familie.Urlaub", Role::Other),
            f("Waise.Kind", Role::Other),
        ];
        let o = tree_order(v);
        let got: Vec<(String, u8)> = o.iter().map(|x| (x.name.clone(), x.depth)).collect();
        let want = [
            ("INBOX", 0), ("INBOX.Familie", 1), ("INBOX.Familie.Urlaub", 2), ("INBOX.Sent", 0),
            ("Archive", 0), ("Archive.2025", 1), ("Rechnungen", 0), ("Rechnungen.2026", 1), ("Waise.Kind", 0),
        ];
        assert_eq!(got, want.map(|(n, d)| (n.to_string(), d)));
        assert_eq!(o[2].leaf(), "Urlaub");
    }

    #[test]
    #[ignore]
    fn header_cache_live() {
        let srv = Server { host: "127.0.0.1".into(), port: Some(3143), user: "test".into(), ..Default::default() };
        let cfg = Arc::new(Config { email: "test@localhost".into(), imap: srv, fetch_limit: 300, ..Default::default() });
        let (tx, rx) = mpsc::channel();
        let mut w = Worker { cfg, pass: "pw".into(), sink: Sink::new(tx, Arc::new(|| {})), sess: None, selected: None, last: None, sent: None, trash: None, cache: HashMap::new(), prefetch: VecDeque::new(), warm: VecDeque::new(), warmed: true, condstore: None };
        let f = "Cachetest";
        w.exec(&Cmd::CreateFolder(f.into()), false).unwrap();
        for i in 0..300 {
            let m = format!("From: a{i}@b.de\r\nTo: test@localhost\r\nSubject: Mail {i}\r\n\r\n{}\r\n", "Text ".repeat(200));
            w.session().unwrap().append(f, m.as_bytes()).unwrap();
        }
        let load = |w: &mut Worker| {
            let t = std::time::Instant::now();
            w.headers(f, false).unwrap();
            let el = t.elapsed();
            (rx.try_iter().filter_map(|(_, e)| if let Ev::Headers { items, cached: false, .. } = e { Some(items) } else { None }).last().unwrap(), el)
        };
        let (a, t1) = load(&mut w);
        let (b, t2) = load(&mut w);
        eprintln!("erstes Laden {t1:?}, Abgleich {t2:?}");
        assert_eq!(a.len(), 300);
        assert_eq!(a.iter().map(|h| (h.uid, &h.subject)).collect::<Vec<_>>(), b.iter().map(|h| (h.uid, &h.subject)).collect::<Vec<_>>());
        // von außen: eine gelesen markieren, eine löschen, eine neue
        let (seen_uid, gone_uid) = (b[5].uid, b[9].uid);
        w.exec(&Cmd::Store(f.into(), vec![seen_uid], "+FLAGS.SILENT (\\Seen)".into()), false).unwrap();
        w.exec(&Cmd::DeleteMany(f.into(), vec![gone_uid]), false).unwrap();
        w.session().unwrap().append(f, &b"From: neu@b.de\r\nSubject: Ganz neu\r\n\r\nx\r\n"[..]).unwrap();
        let (c, _) = load(&mut w);
        assert_eq!(c[0].subject, "Ganz neu");
        assert!(c.iter().find(|h| h.uid == seen_uid).unwrap().seen);
        assert!(!c.iter().any(|h| h.uid == gone_uid));
        w.exec(&Cmd::DeleteFolder(f.into()), false).unwrap();
    }

    /// Dovecot (kann CONDSTORE): `docker run -d -p 127.0.0.1:31143:31143 -e USER_PASSWORD=pw
    /// -v zz-test.conf:/etc/dovecot/conf.d/zz-test.conf dovecot/dovecot` mit `auth_allow_cleartext = yes`
    #[test]
    #[ignore]
    fn condstore_and_disk_cache_live() {
        let port: u16 = std::env::var("RIVET_TEST_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(31143);
        let srv = Server { host: "127.0.0.1".into(), port: Some(port), user: "test".into(), ..Default::default() };
        let cfg = Arc::new(Config { email: "test@localhost".into(), imap: srv, fetch_limit: 300, ..Default::default() });
        drop_disk_cache(&cfg);
        let worker = |cfg: &Arc<Config>| {
            let (tx, rx) = mpsc::channel();
            let w = Worker { cfg: cfg.clone(), pass: "pw".into(), sink: Sink::new(tx, Arc::new(|| {})), sess: None, selected: None, last: None, sent: None, trash: None, cache: HashMap::new(), prefetch: VecDeque::new(), warm: VecDeque::new(), warmed: true, condstore: None };
            (w, rx)
        };
        let (mut w, rx) = worker(&cfg);
        for i in 0..20 {
            let m = format!("From: a{i}@b.de\r\nTo: test@localhost\r\nSubject: Mail {i}\r\n\r\nHallo\r\n");
            w.session().unwrap().append("INBOX", m.as_bytes()).unwrap();
        }
        let last = |rx: &Receiver<(usize, Ev)>| rx.try_iter().filter_map(|(_, e)| if let Ev::Headers { items, cached: false, .. } = e { Some(items) } else { None }).last().unwrap();
        w.headers("INBOX", false).unwrap();
        assert_eq!(last(&rx).len(), 20);
        assert_eq!(w.condstore, Some(true), "Server meldet kein CONDSTORE");
        let ms = w.cache["INBOX"].modseq;
        assert!(ms > 0);
        // neue Mails wurden zum Vorladen vorgemerkt; Vorladen markiert nichts als gelesen
        assert!(!w.prefetch.is_empty());
        while !w.prefetch.is_empty() {
            w.background_step().unwrap();
        }
        assert!(rx.try_iter().any(|(_, e)| matches!(e, Ev::Body { .. })));
        w.headers("INBOX", false).unwrap();
        assert!(last(&rx).iter().all(|h| !h.seen));
        // von außen ändern → Zähler steigt, Abgleich holt es
        let uid = w.cache["INBOX"].items.keys().copied().max().unwrap();
        w.exec(&Cmd::Store("INBOX".into(), vec![uid], "+FLAGS.SILENT (\\Seen)".into()), false).unwrap();
        w.headers("INBOX", false).unwrap();
        assert!(last(&rx).iter().find(|h| h.uid == uid).unwrap().seen);
        assert!(w.cache["INBOX"].modseq > ms);
        // neuer Start: Liste kommt sofort von der Platte, vor dem Abgleich
        let (mut w2, rx2) = worker(&cfg);
        w2.headers("INBOX", false).unwrap();
        let evs: Vec<(usize, bool)> = rx2.try_iter().filter_map(|(_, e)| if let Ev::Headers { items, cached, .. } = e { Some((items.len(), cached)) } else { None }).collect();
        assert_eq!(evs, vec![(20, true), (20, false)]);
        drop_disk_cache(&cfg);
    }
}
