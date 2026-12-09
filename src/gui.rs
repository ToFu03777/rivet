//! Grafische Oberfläche (egui): Kopfleiste, Ordner-Seitenleiste, Nachrichtenliste,
//! Lesebereich, Verfassen-Fenster, Einstellungen und Ersteinrichtung.

use crate::backend::{self, Backend, Cmd, Ev, Folder, Header, Role, Sink, INBOX};
use crate::config::{self, Config, Prefs};
use crate::html;
use crate::images::{self, Images};
use crate::mime::{self, Attachment, Message};
use crate::rules::{self, Rule};
use crate::smtp::{self, AttachSrc, Draft, Kind};
use crate::theme::{self, Theme, THEMES};
use crate::web::{self, Web};
use eframe::egui::{
    self, text::LayoutJob, text::TextWrapping, Align, Align2, Color32, CornerRadius, FontId, Frame, Id, Key,
    Layout, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2,
};
use egui_phosphor::regular as ic;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver},
        Arc,
    },
    thread,
};

#[derive(PartialEq, Clone, Copy)]
enum Conn {
    Off,
    Connecting,
    Online,
    Failed,
}

#[derive(PartialEq, Clone, Copy)]
enum SettingsTab {
    Look,
    Account,
    Rules,
    Signature,
    About,
}

/// Nachricht = (Konto, UID); der Ordner ergibt sich aus der aktuellen Ansicht
type Mk = (usize, u32);

/// Nachricht, die gerade auf einen Ordner gezogen wird
#[derive(Clone)]
/// Gezogene Mails (alle aus einem Konto, wenn mehrere markiert sind)
struct MailDrag(Vec<Mk>);

/// Ordner anlegen, umbenennen oder löschen (Konto, Art, Eingabe)
struct FolderDlg {
    acc: usize,
    kind: FolderOp,
    text: String,
    focus: bool,
}

/// Aktion aus einem Kontextmenü der Seitenleiste
enum SideAct {
    /// Konto, Ordner (None = Posteingang aller Konten), gelesen?
    MarkAll(Option<usize>, Option<String>, bool),
    /// Regel anlegen, die in diesen Ordner einsortiert (None = leere Regel)
    Rule(usize, Option<String>),
    Folder(FolderDlg),
    Rules,
}

enum FolderOp {
    /// neuer Ordner, optional unter diesem Oberordner (IMAP-Name)
    New(Option<String>),
    Rename(String),
    Delete(String),
}

/// Ein eingerichtetes Konto mit eigener Verbindung
struct Acct {
    /// fest für die Lebensdauer der Verbindung (Ereignisse entfernter Konten werden verworfen)
    id: usize,
    cfg: Arc<Config>,
    smtp_pass: Arc<String>,
    backend: Option<Backend>,
    folders: Vec<Folder>,
    conn: Conn,
    push: bool,
    inbox_unread: usize,
}

impl Acct {
    fn name(&self) -> String {
        self.cfg.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| self.cfg.email.clone())
    }
}

struct Composer {
    id: u64,
    /// Absenderkonto
    acc: usize,
    draft: Draft,
    show_cc: bool,
    sending: bool,
    error: Option<String>,
    confirm_discard: bool,
    focus_first: bool,
}

#[derive(Clone)]
struct AccountForm {
    cfg: Config,
    imap_port: String,
    smtp_port: String,
    imap_pass: String,
    smtp_pass: String,
    signature: String,
    testing: bool,
    result: Option<Result<(), String>>,
    /// Suche nach Servereinstellungen gewünscht / läuft für diese Adresse
    want_discover: bool,
    discovering: Option<String>,
    /// Adresse, für die zuletzt gesucht wurde
    discovered_for: String,
    discover_msg: Option<Result<String, String>>,
    /// Server wurden automatisch eingetragen (dürfen bei neuer Adresse ersetzt werden)
    auto_filled: bool,
    /// nach erfolgreicher Suche gleich speichern
    save_after: bool,
}

impl AccountForm {
    fn from(cfg: Option<&Config>) -> Self {
        let cfg = cfg.cloned().unwrap_or_default();
        AccountForm {
            imap_port: cfg.imap.port.unwrap_or(993).to_string(),
            smtp_port: cfg.smtp.port.unwrap_or(465).to_string(),
            imap_pass: cfg.imap.password.clone().unwrap_or_default(),
            smtp_pass: cfg.smtp.password.clone().unwrap_or_default(),
            signature: cfg.signature.clone().unwrap_or_default(),
            discovered_for: cfg.email.clone(),
            cfg,
            testing: false,
            result: None,
            want_discover: false,
            discovering: None,
            discover_msg: None,
            auto_filled: false,
            save_after: false,
        }
    }

    fn to_config(&self) -> Result<Config, String> {
        let mut c = self.cfg.clone();
        c.email = c.email.trim().to_string();
        if !c.email.contains('@') {
            return Err("Bitte eine gültige E-Mail-Adresse eingeben".into());
        }
        if c.imap.host.trim().is_empty() || c.smtp.host.trim().is_empty() {
            return Err("IMAP- und SMTP-Server angeben".into());
        }
        c.imap.port = Some(self.imap_port.trim().parse().map_err(|_| "IMAP-Port ungültig")?);
        c.smtp.port = Some(self.smtp_port.trim().parse().map_err(|_| "SMTP-Port ungültig")?);
        if c.imap.user.trim().is_empty() {
            c.imap.user = c.email.clone();
        }
        if c.smtp.user.trim().is_empty() {
            c.smtp.user = c.imap.user.clone();
        }
        c.imap.password = Some(self.imap_pass.clone()).filter(|p| !p.is_empty());
        c.smtp.password = Some(self.smtp_pass.clone()).filter(|p| !p.is_empty());
        if c.imap.password.is_some() {
            c.imap.password_cmd = None;
        }
        if c.smtp.password.is_some() {
            c.smtp.password_cmd = None;
        }
        if c.imap.password.is_none() && c.imap.password_cmd.is_none() {
            return Err("Passwort angeben".into());
        }
        c.signature = Some(self.signature.clone()).filter(|s| !s.trim().is_empty());
        c.name = c.name.filter(|n| !n.trim().is_empty());
        if c.fetch_limit == 0 {
            c.fetch_limit = 300;
        }
        if c.poll_seconds == 0 {
            c.poll_seconds = 60;
        }
        Ok(c)
    }

    fn domain(&self) -> Option<String> {
        let (_, d) = self.cfg.email.trim().rsplit_once('@')?;
        let d = d.trim().to_lowercase();
        d.contains('.').then_some(d)
    }

    /// Ergebnis der automatischen Einrichtung übernehmen
    fn apply(&mut self, f: &crate::autoconfig::Found) {
        self.cfg.imap.host = f.imap_host.clone();
        self.imap_port = f.imap_port.to_string();
        self.cfg.smtp.host = f.smtp_host.clone();
        self.smtp_port = f.smtp_port.to_string();
        self.cfg.smtp.starttls = (f.smtp_starttls != (f.smtp_port == 587)).then_some(f.smtp_starttls);
        if let Some(u) = &f.user {
            self.cfg.imap.user = u.clone();
            self.cfg.smtp.user = u.clone();
        } else if self.auto_filled || self.cfg.imap.user.trim().is_empty() {
            self.cfg.imap.user.clear();
            self.cfg.smtp.user.clear();
        }
        self.auto_filled = true;
    }
}

pub struct RivetApp {
    ctx: egui::Context,
    rx: Receiver<(usize, Ev)>,
    sink: Sink,
    accts: Vec<Acct>,
    next_acc_id: usize,
    prefs: Prefs,
    theme: Theme,

    /// Konto des angezeigten Ordners (ohne Bedeutung im gemeinsamen Posteingang)
    acc: usize,
    /// gemeinsamer Posteingang aller Konten
    unified: bool,
    current: String,
    headers: Vec<Header>,
    view: Vec<usize>,
    view_dirty: bool,
    search: String,
    only_unread: bool,
    selected: Option<Mk>,
    /// Mehrfachauswahl (Strg/Umschalt+Klick); leer = nur `selected`
    marked: Vec<Mk>,
    /// Zwischengespeicherte Listen (und geöffnete Mails) anderer Ordner: (Konto bzw. MAX = alle, Ordner)
    stash: HashMap<(usize, String), (Vec<Header>, HashMap<Mk, Arc<Message>>)>,
    bodies: HashMap<Mk, Arc<Message>>,
    loading: Option<Mk>,
    pending_reply: Option<(Mk, Kind)>,
    list_offset: Option<f32>,
    list_view_h: f32,
    list_scroll: f32,

    status: String,
    status_err: bool,

    composers: Vec<Composer>,
    next_id: u64,
    settings: Option<SettingsTab>,
    form: AccountForm,
    rules: Vec<Rule>,
    rule_state: rules::State,
    /// geöffnete Regel im Editor
    rule_edit: Option<usize>,
    /// „Jetzt anwenden“: nächste Posteingangslisten komplett prüfen
    rules_now: bool,
    /// Signaturen im Bearbeitungsreiter (je Konto) und ob ungespeichert
    sig_edit: Vec<String>,
    /// bearbeitetes Konto im Formular (None = neues Konto)
    form_idx: Option<usize>,
    /// „Konto entfernen“ wurde einmal geklickt (Bestätigung ausstehend)
    confirm_remove: bool,
    confirm_delete: Option<Vec<Mk>>,
    folder_dlg: Option<FolderDlg>,
    /// „Quelltext anzeigen“: (Betreff, Rohdaten)
    source: Option<(String, Arc<Vec<u8>>)>,
    focus_search: bool,
    title: String,

    images: Images,
    web: Web,
    live: web::Live,
    /// Suchleiste im Lesebereich (Text), falls offen
    find: Option<String>,
    find_focus: bool,
    /// die eingebettete Ansicht war im letzten Bild zu sehen
    live_used: bool,
    /// Nachrichten (Ordner, UID), für die externe Bilder geladen werden dürfen
    remote_ok: HashSet<(String, u32)>,
    /// Nachrichten, die als reiner Text statt HTML angezeigt werden
    text_view: HashSet<(String, u32)>,
}

impl RivetApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        setup_fonts(&ctx);
        let prefs = config::load_prefs();
        let theme = theme::by_name(&prefs.theme);
        theme::apply(&ctx, &theme);
        if (prefs.zoom - 1.0).abs() > 0.01 {
            ctx.set_zoom_factor(prefs.zoom.clamp(0.6, 2.5));
        }

        let (tx, rx) = mpsc::channel();
        let wake_ctx = ctx.clone();
        let sink = Sink::new(tx, Arc::new(move || wake_ctx.request_repaint()));

        let mut app = RivetApp {
            images: Images::new(ctx.clone()),
            web: Web::new(ctx.clone()),
            live: web::Live::new(ctx.clone()),
            find: None,
            find_focus: false,
            live_used: false,
            remote_ok: HashSet::new(),
            text_view: HashSet::new(),
            ctx,
            rx,
            sink,
            accts: vec![],
            next_acc_id: 1,
            prefs,
            theme,
            acc: 0,
            unified: false,
            current: INBOX.into(),
            headers: vec![],
            view: vec![],
            view_dirty: true,
            search: String::new(),
            only_unread: false,
            selected: None,
            marked: Vec::new(),
            stash: HashMap::new(),
            bodies: HashMap::new(),
            loading: None,
            pending_reply: None,
            list_offset: None,
            list_view_h: 400.0,
            list_scroll: 0.0,
            status: String::new(),
            status_err: false,
            composers: vec![],
            next_id: 1,
            settings: None,
            form: AccountForm::from(None),
            rules: vec![],
            rule_state: rules::State::load(),
            rule_edit: None,
            rules_now: false,
            sig_edit: vec![],
            form_idx: None,
            confirm_remove: false,
            confirm_delete: None,
            folder_dlg: None,
            source: None,
            focus_search: false,
            title: String::new(),
        };
        match rules::load() {
            Ok(r) => app.rules = r,
            Err(e) => app.error(format!("{e:#}")),
        }
        Self::sync_body_terms(&app.rules);
        match config::load_all() {
            Ok(list) => {
                if let Some(c) = list.first() {
                    app.form = AccountForm::from(Some(c));
                    app.form_idx = Some(0);
                }
                app.start_all(list);
            }
            Err(e) => app.error(format!("{e:#}")),
        }
        app
    }

    // ---------- Verbindung ----------

    /// Alle Konten (neu) verbinden; die Ansicht beginnt beim gemeinsamen Posteingang.
    fn start_all(&mut self, list: Vec<Config>) {
        self.accts.clear(); // alte Threads beenden
        self.stash.clear(); // Kontennummern können sich verschoben haben
        for c in list {
            let a = self.make_acct(c);
            self.accts.push(a);
        }
        for i in 0..self.accts.len() {
            self.connect(i);
        }
        self.reset_view(0, self.accts.len() > 1, INBOX.into());
    }

    fn make_acct(&mut self, c: Config) -> Acct {
        self.next_acc_id += 1;
        Acct { id: self.next_acc_id, cfg: Arc::new(c), smtp_pass: Arc::new(String::new()), backend: None, folders: vec![], conn: Conn::Off, push: false, inbox_unread: 0 }
    }

    /// Verbindung eines Kontos (neu) aufbauen
    fn connect(&mut self, i: usize) {
        let Some(a) = self.accts.get_mut(i) else { return };
        a.backend = None;
        a.folders.clear();
        a.inbox_unread = 0;
        let c = a.cfg.clone();
        let id = a.id;
        let imap_pass = match c.imap.secret() {
            Ok(Some(p)) => p,
            Ok(None) => {
                a.conn = Conn::Failed;
                return self.error(format!("{}: kein IMAP-Passwort hinterlegt", c.email));
            }
            Err(e) => {
                a.conn = Conn::Failed;
                return self.error(format!("{}: {e:#}", c.email));
            }
        };
        let smtp_pass = match c.smtp.secret() {
            Ok(p) => p.unwrap_or_else(|| imap_pass.clone()),
            Err(e) => {
                a.conn = Conn::Failed;
                return self.error(format!("{}: {e:#}", c.email));
            }
        };
        a.smtp_pass = Arc::new(smtp_pass);
        a.conn = Conn::Connecting;
        let b = Backend::start(c, imap_pass, self.sink.for_acc(id));
        b.send(Cmd::Folders);
        b.send(Cmd::Open(INBOX.into()));
        a.backend = Some(b);
        self.info(format!("{} Verbinde …", ic::CIRCLE_NOTCH));
    }

    fn view_slot(&self) -> (usize, String) {
        (if self.unified { usize::MAX } else { self.acc }, self.current.clone())
    }

    /// Ansicht wechseln. Die bisherige Liste wird zwischengespeichert, eine schon einmal geöffnete
    /// erscheint sofort wieder (der Server gleicht sie danach ab).
    fn reset_view(&mut self, acc: usize, unified: bool, folder: String) {
        if !self.headers.is_empty() {
            let slot = self.view_slot();
            let (h, b) = (std::mem::take(&mut self.headers), std::mem::take(&mut self.bodies));
            self.stash.insert(slot, (h, b));
        }
        self.acc = acc;
        self.unified = unified;
        self.current = folder;
        let (h, b) = self.stash.remove(&self.view_slot()).unwrap_or_default();
        self.headers = h;
        self.bodies = b;
        self.selected = None;
        self.marked.clear();
        self.loading = None;
        self.pending_reply = None;
        self.view_dirty = true;
        self.list_offset = Some(0.0);
    }

    fn multi(&self) -> bool {
        self.accts.len() > 1
    }

    /// Ordner, in dem eine Nachricht des Kontos `acc` in der aktuellen Ansicht liegt
    fn folder_of(&self, _acc: usize) -> String {
        if self.unified {
            INBOX.into()
        } else {
            self.current.clone()
        }
    }

    /// Schlüssel „Konto:Ordner“ (für Einstellungen je Nachricht und Bild-Zwischenspeicher)
    fn view_key(&self, acc: usize) -> String {
        format!("{acc}:{}", self.folder_of(acc))
    }

    fn in_view(&self, acc: usize, folder: &str) -> bool {
        if self.unified {
            folder.eq_ignore_ascii_case(INBOX)
        } else {
            acc == self.acc && folder == self.current
        }
    }

    fn total_unread(&self) -> usize {
        self.accts.iter().map(|a| a.inbox_unread).sum()
    }

    fn any_conn(&self, c: Conn) -> bool {
        self.accts.iter().any(|a| a.conn == c)
    }

    /// Konto, von dem neue Mails standardmäßig gesendet werden
    fn default_acc(&self) -> usize {
        if self.unified {
            0
        } else {
            self.acc.min(self.accts.len().saturating_sub(1))
        }
    }

    /// Angezeigte Liste neu laden (gemeinsamer Posteingang: alle Konten)
    fn refresh_view(&self) {
        for (i, a) in self.accts.iter().enumerate() {
            if let Some(b) = &a.backend {
                b.send(Cmd::Folders);
                if self.unified {
                    b.send(Cmd::Refresh(INBOX.into()));
                } else if i == self.acc {
                    b.send(Cmd::Refresh(self.current.clone()));
                }
            }
        }
    }
    fn cmd(&self, acc: usize, c: Cmd) {
        if let Some(b) = self.accts.get(acc).and_then(|a| a.backend.as_ref()) {
            b.send(c);
        }
    }
    fn info(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.status_err = false;
    }
    fn error(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.status_err = true;
    }

    // ---------- Ereignisse aus dem Hintergrund ----------

    fn poll(&mut self) {
        while let Ok((id, ev)) = self.rx.try_recv() {
            // Konto-ID → aktuelle Position (entfernte Konten: ungültig)
            let pos = self.accts.iter().position(|a| a.id == id);
            let valid = pos.is_some();
            let acc = pos.unwrap_or(usize::MAX);
            match ev {
                Ev::Online if valid => self.accts[acc].conn = Conn::Online,
                Ev::Folders(f) if valid => self.accts[acc].folders = f,
                Ev::Headers { folder, mut items, cached } if valid => {
                    for h in &mut items {
                        h.acc = acc;
                    }
                    if folder.eq_ignore_ascii_case(INBOX) && cached {
                        self.accts[acc].inbox_unread = items.iter().filter(|h| !h.seen).count();
                    } else if folder.eq_ignore_ascii_case(INBOX) {
                        self.accts[acc].inbox_unread = items.iter().filter(|h| !h.seen).count();
                        let email = self.accts[acc].cfg.email.clone();
                        let new: Vec<Header> = self.rule_state.take_new(&email, &items).into_iter().cloned().collect();
                        let mut gone = self.apply_rules(acc, &new, true);
                        if self.rules_now {
                            // alle vorhandenen Mails, aber ohne automatische Antworten
                            let rest: Vec<Header> = items.iter().filter(|h| !gone.contains(&h.uid)).cloned().collect();
                            gone.extend(self.apply_rules(acc, &rest, false));
                            if acc + 1 >= self.accts.len() {
                                self.rules_now = false;
                            }
                        }
                        if !gone.is_empty() {
                            items.retain(|h| !gone.contains(&h.uid));
                        }
                        self.rule_state.save(chrono::Utc::now().timestamp());
                    }
                    if self.in_view(acc, &folder) {
                        if self.unified {
                            self.headers.retain(|h| h.acc != acc);
                            self.headers.extend(items);
                            self.headers.sort_by(|a, b| b.ts.cmp(&a.ts).then(b.uid.cmp(&a.uid)));
                        } else {
                            self.headers = items;
                        }
                        self.view_dirty = true;
                        if let Some(sel) = self.selected {
                            if !self.headers.iter().any(|h| (h.acc, h.uid) == sel) {
                                self.selected = None;
                            }
                        }
                        let hs = &self.headers;
                        self.marked.retain(|m| hs.iter().any(|h| (h.acc, h.uid) == *m));
                        let unread = self.headers.iter().filter(|h| !h.seen).count();
                        self.info(format!("{} Nachrichten · {} ungelesen", self.headers.len(), unread));
                    }
                }
                Ev::Body { folder, uid, msg } if valid => {
                    if self.in_view(acc, &folder) {
                        if self.bodies.len() > 150 {
                            let keep = self.selected;
                            self.bodies.retain(|k, _| Some(*k) == keep);
                        }
                        let mk = (acc, uid);
                        self.bodies.insert(mk, Arc::from(msg));
                        if self.loading == Some(mk) {
                            self.loading = None;
                        }
                        if let Some((u, kind)) = self.pending_reply {
                            if u == mk {
                                self.pending_reply = None;
                                self.respond(mk, kind);
                            }
                        }
                    }
                }
                Ev::NewMail(new) if valid => {
                    // Regeln laufen über die Posteingangsliste (erfasst auch woanders gelesene Mails)
                    let ruled = self.rules.iter().any(|r| r.enabled && r.applies_to(&self.accts[acc].cfg.email));
                    if self.in_view(acc, INBOX) || ruled {
                        self.cmd(acc, Cmd::Refresh(INBOX.into()));
                    } else {
                        self.accts[acc].inbox_unread += new.len();
                    }
                    // keine Benachrichtigung für Mails, die eine Regel wegsortiert oder als gelesen markiert
                    let email = self.accts[acc].cfg.email.clone();
                    let new: Vec<Header> = new
                        .into_iter()
                        .filter(|h| {
                            let o = rules::evaluate(&self.rules, &email, h);
                            !(o.delete || o.mark_read || o.move_to.is_some_and(|f| !f.eq_ignore_ascii_case(INBOX)))
                        })
                        .collect();
                    if !new.is_empty() {
                        self.notify(acc, &new);
                    }
                }
                Ev::Push(on) if valid => self.accts[acc].push = on,
                Ev::Status(s) => {
                    if valid && self.accts[acc].conn != Conn::Online {
                        self.accts[acc].conn = Conn::Connecting;
                    }
                    self.info(s)
                }
                Ev::Error(e) => {
                    self.loading = None;
                    self.pending_reply = None;
                    if valid && (e.contains("Verbindung") || e.contains("Login") || e.contains("DNS") || e.contains("TLS")) {
                        self.accts[acc].conn = Conn::Failed;
                    }
                    let e = if valid && self.multi() { format!("{}: {e}", self.accts[acc].cfg.email) } else { e };
                    self.error(e);
                }
                Ev::Sent(id) => {
                    self.composers.retain(|c| c.id != id);
                    self.info(format!("{} Nachricht gesendet", ic::CHECK_CIRCLE));
                }
                Ev::SendFailed(id, e) => {
                    if let Some(c) = self.composers.iter_mut().find(|c| c.id == id) {
                        c.sending = false;
                        c.error = Some(e);
                    }
                }
                Ev::Picked(target, paths) => {
                    if !paths.is_empty() {
                        self.attach(target, paths);
                    }
                }
                Ev::Autoconfig(email, r) => {
                    if self.form.discovering.as_deref() == Some(email.as_str()) {
                        self.form.discovering = None;
                        match r {
                            Ok(f) => {
                                self.form.apply(&f);
                                self.form.discover_msg = Some(Ok(format!("Gefunden über {}: {} · {}", f.source, f.imap_host, f.smtp_host)));
                                if std::mem::take(&mut self.form.save_after) {
                                    self.save_account();
                                    if self.form.result.is_none() && !self.accts.is_empty() {
                                        self.settings = None;
                                    }
                                }
                            }
                            Err(e) => {
                                self.form.save_after = false;
                                self.form.discover_msg = Some(Err(e));
                            }
                        }
                    }
                }
                Ev::LoginTest(r) => {
                    self.form.testing = false;
                    self.form.result = Some(match r {
                        None => Ok(()),
                        Some(e) => Err(e),
                    });
                }
                // Ereignis eines inzwischen entfernten Kontos
                _ => {}
            }
        }
    }
    fn notify(&self, acc: usize, new: &[Header]) {
        if !self.prefs.notifications {
            return;
        }
        let focused = self.ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if focused && self.in_view(acc, INBOX) {
            return;
        }
        let (mut summary, body) = if new.len() == 1 {
            (new[0].from.clone(), new[0].subject.clone())
        } else {
            (
                format!("{} neue Nachrichten", new.len()),
                new.iter().take(3).map(|h| format!("{}: {}", h.from, h.subject)).collect::<Vec<_>>().join("\n"),
            )
        };
        if self.multi() {
            summary = format!("{summary} · {}", self.accts[acc].cfg.email);
        }
        desktop_notify(summary, body);
    }
    // ---------- Aktionen ----------

    fn open_folder(&mut self, acc: usize, name: String) {
        if self.unified || acc != self.acc || name != self.current {
            self.reset_view(acc, false, name.clone());
        }
        self.info(format!("{} Lade …", ic::CIRCLE_NOTCH));
        self.cmd(acc, Cmd::Open(name));
    }

    /// Gemeinsamer Posteingang aller Konten
    fn open_unified(&mut self) {
        if !self.unified {
            self.reset_view(0, true, INBOX.into());
        }
        self.info(format!("{} Lade …", ic::CIRCLE_NOTCH));
        for i in 0..self.accts.len() {
            self.cmd(i, Cmd::Open(INBOX.into()));
        }
    }
    fn select(&mut self, mk: Mk) {
        self.marked.clear();
        self.selected = Some(mk);
        let folder = self.folder_of(mk.0);
        if !self.bodies.contains_key(&mk) {
            self.loading = Some(mk);
            self.cmd(mk.0, Cmd::Body(folder.clone(), mk.1));
        }
        let preloaded = self.bodies.contains_key(&mk) && self.loading != Some(mk);
        let mut tell_server = false;
        if let Some(h) = self.headers.iter_mut().find(|h| (h.acc, h.uid) == mk) {
            if !h.seen {
                h.seen = true;
                tell_server = preloaded;
                if folder.eq_ignore_ascii_case(INBOX) {
                    if let Some(a) = self.accts.get_mut(mk.0) {
                        a.inbox_unread = a.inbox_unread.saturating_sub(1);
                    }
                }
            }
        }
        // vorgeladener Text: der Server erfährt das Lesen sonst nicht (Cmd::Body setzt \Seen selbst)
        if tell_server {
            self.cmd(mk.0, Cmd::Store(folder, vec![mk.1], "+FLAGS.SILENT (\\Seen)".into()));
        }
    }
    fn move_selection(&mut self, delta: isize) {
        if self.view.is_empty() {
            return;
        }
        let pos = self
            .selected
            .and_then(|u| self.view.iter().position(|&i| (self.headers[i].acc, self.headers[i].uid) == u))
            .map(|p| p as isize)
            .unwrap_or(-1);
        let np = (pos + delta).clamp(0, self.view.len() as isize - 1) as usize;
        let h = &self.headers[self.view[np]];
        let mk = (h.acc, h.uid);
        if Some(mk) != self.selected {
            self.select(mk);
            // sichtbar halten
            let rh = self.row_h();
            let top = np as f32 * rh;
            if top < self.list_scroll {
                self.list_offset = Some(top);
            } else if top + rh > self.list_scroll + self.list_view_h {
                self.list_offset = Some(top + rh - self.list_view_h);
            }
        }
    }

    /// Die Mails, auf die Aktionen wirken: Mehrfachauswahl, sonst die ausgewählte
    fn picked(&self) -> Vec<Mk> {
        if self.marked.is_empty() {
            self.selected.into_iter().collect()
        } else {
            self.marked.clone()
        }
    }
    fn multi_sel(&self) -> bool {
        self.marked.len() > 1
    }

    /// Klick in der Liste: normal = auswählen, Strg = dazu/weg, Umschalt = Bereich ab der Auswahl
    fn click_row(&mut self, mk: Mk, m: egui::Modifiers) {
        let pos = |s: &Self, k: Mk| s.view.iter().position(|&i| (s.headers[i].acc, s.headers[i].uid) == k);
        if m.shift {
            if let (Some(a), Some(b)) = (self.selected.and_then(|k| pos(self, k)), pos(self, mk)) {
                let (lo, hi) = (a.min(b), a.max(b));
                self.marked = self.view[lo..=hi].iter().map(|&i| (self.headers[i].acc, self.headers[i].uid)).collect();
                return; // `selected` bleibt Anker für den nächsten Umschalt+Klick
            }
        } else if m.command {
            if self.marked.is_empty() {
                self.marked.extend(self.selected);
            }
            if let Some(p) = self.marked.iter().position(|&k| k == mk) {
                self.marked.remove(p);
            } else {
                self.marked.push(mk);
            }
            match self.marked.len() {
                0 => self.selected = None,
                1 => {
                    let only = self.marked[0];
                    self.select(only);
                }
                _ => self.selected = Some(mk),
            }
            return;
        }
        self.select(mk);
    }

    /// U / Knopf: sind ungelesene dabei, alle als gelesen markieren, sonst alle als ungelesen
    fn toggle_seen_picked(&mut self) {
        let p = self.picked();
        let any_unread = self.headers.iter().any(|h| p.contains(&(h.acc, h.uid)) && !h.seen);
        self.set_seen(&p, any_unread);
    }

    fn toggle_seen(&mut self, mk: Mk) {
        let seen = self.headers.iter().find(|h| (h.acc, h.uid) == mk).is_some_and(|h| h.seen);
        self.set_seen(&[mk], !seen);
    }
    /// Gelesen-Status mehrerer Mails setzen (ein Befehl je Konto)
    fn set_seen(&mut self, mks: &[Mk], seen: bool) {
        let mut by_acc: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        for h in self.headers.iter_mut().filter(|h| mks.contains(&(h.acc, h.uid)) && h.seen != seen) {
            h.seen = seen;
            by_acc.entry(h.acc).or_default().push(h.uid);
        }
        for (acc, uids) in by_acc {
            let folder = self.folder_of(acc);
            if folder.eq_ignore_ascii_case(INBOX) {
                if let Some(a) = self.accts.get_mut(acc) {
                    a.inbox_unread = if seen { a.inbox_unread.saturating_sub(uids.len()) } else { a.inbox_unread + uids.len() };
                }
            }
            let op = if seen { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
            self.cmd(acc, Cmd::Store(folder, uids, op.into()));
        }
        self.view_dirty = true;
    }
    /// Mails aus der Liste nehmen und danach die nächste auswählen (falls die Auswahl betroffen war)
    fn drop_rows(&mut self, mks: &[Mk]) {
        let first = self.view.iter().position(|&i| mks.contains(&(self.headers[i].acc, self.headers[i].uid)));
        let hit = self.selected.is_some_and(|s| mks.contains(&s)) || self.marked.iter().any(|m| mks.contains(m));
        self.headers.retain(|h| !mks.contains(&(h.acc, h.uid)));
        for m in mks {
            self.bodies.remove(m);
        }
        self.marked.retain(|m| !mks.contains(m));
        self.view_dirty = true;
        self.rebuild_view();
        if hit {
            self.selected = None;
            self.marked.clear();
            if let Some(&i) = first.and_then(|p| self.view.get(p.min(self.view.len().saturating_sub(1)))) {
                let next = (self.headers[i].acc, self.headers[i].uid);
                self.select(next);
            }
        }
    }
    fn delete(&mut self, mks: &[Mk]) {
        for &(acc, uid) in mks {
            self.cmd(acc, Cmd::Delete(self.folder_of(acc), uid));
        }
        self.drop_rows(mks);
        self.info(format!("{} {} gelöscht", ic::TRASH, count_label(mks.len())));
    }
    /// Alle Mails eines Ordners (None = Posteingang) eines Kontos (None = aller Konten) markieren
    fn mark_all(&mut self, acc: Option<usize>, folder: Option<String>, seen: bool) {
        let accs: Vec<usize> = match acc {
            Some(a) => vec![a],
            None => (0..self.accts.len()).collect(),
        };
        for a in accs {
            let f = folder.clone().unwrap_or_else(|| INBOX.to_string());
            // sofort anzeigen, der Server bestätigt mit neu geladenen Kopfzeilen
            if self.in_view(a, &f) {
                for h in self.headers.iter_mut().filter(|h| h.acc == a) {
                    h.seen = seen;
                }
                self.view_dirty = true;
            }
            if f.eq_ignore_ascii_case(INBOX) && seen {
                self.accts[a].inbox_unread = 0;
            }
            self.cmd(a, Cmd::MarkAll(f, seen));
        }
        self.info(format!("{} Alle als {} markiert", ic::ENVELOPE_OPEN, if seen { "gelesen" } else { "ungelesen" }));
    }

    /// Regel anlegen, die neue Mails in `target` einsortiert (Bedingung trägt der Nutzer ein)
    fn rule_for_folder(&mut self, acc: usize, target: Option<String>) {
        let mut r = Rule::new();
        if let Some(t) = &target {
            let label = self.accts.get(acc).and_then(|a| a.folders.iter().find(|f| &f.name == t)).map_or_else(|| mime::decode_utf7(t), |f| folder_label(f).1);
            r.name = format!("In „{label}“ einsortieren");
            r.move_to = t.clone();
        }
        if self.multi() {
            r.account = self.accts.get(acc).map(|a| a.cfg.email.clone()).unwrap_or_default();
        }
        self.rules.push(r);
        self.rule_edit = Some(self.rules.len() - 1);
        self.save_rules();
        self.settings = Some(SettingsTab::Rules);
    }

    /// Nachrichten in einen anderen Ordner desselben Kontos verschieben
    fn move_to(&mut self, mks: &[Mk], target: String) {
        let Some(&(acc, _)) = mks.first() else { return };
        let src = self.folder_of(acc);
        let mks: Vec<Mk> = mks.iter().copied().filter(|m| m.0 == acc).collect();
        if src == target {
            return;
        }
        self.cmd(acc, Cmd::Move(src, mks.iter().map(|m| m.1).collect(), target.clone()));
        self.drop_rows(&mks);
        let label = self.accts.get(acc).and_then(|a| a.folders.iter().find(|f| f.name == target)).map_or_else(|| mime::decode_utf7(&target), |f| folder_label(f).1);
        self.info(format!("{} {} verschoben nach „{label}“", ic::FOLDER_SIMPLE, count_label(mks.len())));
    }

    /// IMAP-Name für einen neuen Ordner: unter dem Oberordner, sonst dort, wo der Server eigene Ordner ablegt
    fn new_folder_name(&self, acc: usize, parent: Option<&str>, leaf: &str) -> String {
        let folders = self.accts.get(acc).map(|a| a.folders.as_slice()).unwrap_or(&[]);
        let delim = folders.iter().find_map(|f| f.delim.clone()).unwrap_or_else(|| "/".into());
        let leaf = mime::encode_utf7(&leaf.replace(delim.as_str(), "-"));
        match parent {
            Some(p) => format!("{p}{delim}{leaf}"),
            None => {
                // Server wie Courier/ältere Dovecot erlauben eigene Ordner nur unter INBOX
                let prefix = format!("INBOX{delim}");
                let own: Vec<&Folder> = folders.iter().filter(|f| f.role != Role::Inbox).collect();
                if !own.is_empty() && own.iter().all(|f| f.name.starts_with(&prefix)) {
                    format!("{prefix}{leaf}")
                } else {
                    leaf
                }
            }
        }
    }

    fn folder_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.folder_dlg else { return };
        let t = self.theme;
        let mut result = None;
        let (title, hint, ok) = match &d.kind {
            FolderOp::New(None) => ("Neuer Ordner".to_string(), None, "Anlegen"),
            FolderOp::New(Some(p)) => ("Neuer Unterordner".to_string(), Some(format!("in „{}“", mime::decode_utf7(p))), "Anlegen"),
            FolderOp::Rename(n) => ("Ordner umbenennen".to_string(), Some(mime::decode_utf7(n)), "Umbenennen"),
            FolderOp::Delete(n) => (format!("„{}“ löschen?", mime::decode_utf7(n)), None, "Löschen"),
        };
        let modal = egui::Modal::new(Id::unique("folder-dlg")).show(ctx, |ui| {
            ui.set_width(dlg_width(ui));
            ui.label(RichText::new(title).size(17.0).family(bold()));
            if let Some(h) = &hint {
                ui.label(RichText::new(h).size(12.5).color(t.weak));
            }
            ui.add_space(8.0);
            let delete = matches!(d.kind, FolderOp::Delete(_));
            if delete {
                ui.label(RichText::new("Der Ordner wird samt aller Nachrichten und Unterordner auf dem Server gelöscht. Das lässt sich nicht rückgängig machen.").color(t.danger));
            } else {
                let r = ui.add(egui::TextEdit::singleline(&mut d.text).hint_text("Name, z. B. Rechnungen").desired_width(f32::INFINITY));
                if d.focus {
                    r.request_focus();
                    d.focus = false;
                }
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let valid = delete || !d.text.trim().is_empty();
                let enter = ui.input(|i| i.key_pressed(Key::Enter));
                if ui.add_enabled_ui(valid, |ui| accent_button(ui, &t, ok)).inner.clicked() || (valid && enter) {
                    result = Some(true);
                }
                if ui.button("Abbrechen").clicked() {
                    result = Some(false);
                }
            });
        });
        if modal.should_close() && result.is_none() {
            result = Some(false);
        }
        match result {
            Some(true) => {
                let d = self.folder_dlg.take().expect("Dialog offen");
                let leaf = d.text.trim().to_string();
                let cmd = match &d.kind {
                    FolderOp::New(parent) => Cmd::CreateFolder(self.new_folder_name(d.acc, parent.as_deref(), &leaf)),
                    FolderOp::Rename(old) => {
                        let delim = self.accts.get(d.acc).and_then(|a| a.folders.iter().find(|f| &f.name == old)).and_then(|f| f.delim.clone());
                        let parent = delim.as_deref().and_then(|dl| old.rsplit_once(dl).map(|(p, _)| p.to_string()));
                        let new = self.new_folder_name(d.acc, parent.as_deref(), &leaf);
                        if !self.unified && self.acc == d.acc && self.current == *old {
                            self.open_folder(d.acc, INBOX.into());
                        }
                        Cmd::RenameFolder(old.clone(), new)
                    }
                    FolderOp::Delete(name) => {
                        if !self.unified && self.acc == d.acc && (self.current == *name || self.current.starts_with(name.as_str())) {
                            self.open_folder(d.acc, INBOX.into());
                        }
                        Cmd::DeleteFolder(name.clone())
                    }
                };
                self.cmd(d.acc, cmd);
            }
            Some(false) => self.folder_dlg = None,
            None => {}
        }
    }

    fn compose(&mut self, acc: usize, draft: Draft) {
        let id = self.next_id;
        self.next_id += 1;
        let show_cc = !draft.cc.is_empty() || !draft.bcc.is_empty();
        self.composers.push(Composer {
            id,
            acc,
            draft,
            show_cc,
            sending: false,
            error: None,
            confirm_discard: false,
            focus_first: true,
        });
    }
    fn new_mail(&mut self) {
        let acc = self.default_acc();
        let Some(a) = self.accts.get(acc) else {
            self.open_account_settings(None);
            return;
        };
        let d = smtp::new_draft(&a.cfg);
        self.compose(acc, d);
    }

    /// Kontoeinstellungen öffnen: bestehendes Konto bearbeiten oder (None) neues anlegen
    fn open_account_settings(&mut self, idx: Option<usize>) {
        let idx = idx.filter(|&i| i < self.accts.len());
        self.form = AccountForm::from(idx.map(|i| &*self.accts[i].cfg));
        self.form_idx = idx;
        self.confirm_remove = false;
        self.settings = Some(SettingsTab::Account);
    }
    /// Antworten gehen von dem Konto aus, bei dem die Mail ankam
    fn respond(&mut self, mk: Mk, kind: Kind) {
        let Some(cfg) = self.accts.get(mk.0).map(|a| a.cfg.clone()) else { return };
        match self.bodies.get(&mk).cloned() {
            Some(m) => self.compose(mk.0, smtp::respond(&cfg, &m, kind)),
            None => {
                self.pending_reply = Some((mk, kind));
                self.cmd(mk.0, Cmd::Body(self.folder_of(mk.0), mk.1));
            }
        }
    }
    fn send(&mut self, id: u64) {
        let Some(c) = self.composers.iter_mut().find(|c| c.id == id) else { return };
        let Some(a) = self.accts.get(c.acc) else { return };
        let cfg = a.cfg.clone();
        let pass = a.smtp_pass.clone();
        let cmd = a.backend.as_ref().map(|b| b.cmd.clone());
        c.sending = true;
        c.error = None;
        let draft = c.draft.clone();
        let sink = self.sink.clone();
        thread::spawn(move || {
            let res = smtp::build(&cfg, &draft).and_then(|m| smtp::send(&cfg, &pass, &m).map(|_| m.formatted()));
            match res {
                Ok(bytes) => {
                    if let Some(c) = cmd {
                        let _ = c.send(Cmd::AppendSent(bytes));
                    }
                    sink.send(Ev::Sent(id));
                }
                Err(e) => sink.send(Ev::SendFailed(id, format!("{e:#}"))),
            }
        });
    }

    fn attach(&mut self, target: Option<u64>, paths: Vec<PathBuf>) {
        let files: Vec<AttachSrc> = paths.into_iter().filter(|p| p.is_file()).map(AttachSrc::File).collect();
        if files.is_empty() {
            return;
        }
        let idx = match target {
            Some(id) => self.composers.iter().position(|c| c.id == id),
            None => (!self.composers.is_empty()).then(|| self.composers.len() - 1),
        };
        match idx {
            Some(i) => self.composers[i].draft.attachments.extend(files),
            None => {
                let acc = self.default_acc();
                let Some(a) = self.accts.get(acc) else { return };
                let mut d = smtp::new_draft(&a.cfg);
                d.attachments = files;
                self.compose(acc, d);
            }
        }
    }

    fn pick_files(&self, target: u64) {
        let sink = self.sink.clone();
        thread::spawn(move || {
            let files = rfd::FileDialog::new().set_title("Dateien anhängen").pick_files().unwrap_or_default();
            sink.send(Ev::Picked(Some(target), files));
        });
    }

    fn save_attachment(&self, a: &Attachment) {
        self.save_file("Anhang speichern", a.safe_name(), a.data.clone());
    }

    fn save_file(&self, title: &'static str, name: String, data: Vec<u8>) {
        let sink = self.sink.clone();
        thread::spawn(move || {
            let mut dlg = rfd::FileDialog::new().set_title(title).set_file_name(&name);
            if let Some(d) = dirs::download_dir() {
                dlg = dlg.set_directory(d);
            }
            if let Some(p) = dlg.save_file() {
                match std::fs::write(&p, &data) {
                    Ok(()) => sink.send(Ev::Status(format!("{} Gespeichert: {}", ic::CHECK_CIRCLE, p.display()))),
                    Err(e) => sink.send(Ev::Error(format!("Speichern fehlgeschlagen: {e}"))),
                }
            }
        });
    }

    fn save_all(&self, list: &[Attachment]) {
        let items: Vec<(String, Vec<u8>)> = list.iter().map(|a| (a.safe_name(), a.data.clone())).collect();
        let sink = self.sink.clone();
        thread::spawn(move || {
            let mut dlg = rfd::FileDialog::new().set_title("Alle Anhänge speichern in …");
            if let Some(d) = dirs::download_dir() {
                dlg = dlg.set_directory(d);
            }
            if let Some(dir) = dlg.pick_folder() {
                let mut n = 0;
                for (name, data) in items {
                    if std::fs::write(unique_path(&dir, &name), data).is_ok() {
                        n += 1;
                    }
                }
                sink.send(Ev::Status(format!("{} {n} Anhänge gespeichert in {}", ic::CHECK_CIRCLE, dir.display())));
            }
        });
    }

    fn open_attachment(&self, uid: u32, a: &Attachment) {
        let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("rivet").join(uid.to_string());
        let path = dir.join(a.safe_name());
        let data = a.data.clone();
        let sink = self.sink.clone();
        thread::spawn(move || {
            let res = std::fs::create_dir_all(&dir)
                .and_then(|_| std::fs::write(&path, data))
                .and_then(|_| std::process::Command::new("xdg-open").arg(&path).spawn().map(|_| ()));
            if let Err(e) = res {
                sink.send(Ev::Error(format!("Öffnen fehlgeschlagen: {e}")));
            }
        });
    }

    fn set_prefs(&mut self) {
        self.theme = theme::by_name(&self.prefs.theme);
        theme::apply(&self.ctx, &self.theme);
        config::save_prefs(&self.prefs);
    }

    // ---------- Liste filtern ----------

    fn rebuild_view(&mut self) {
        if !self.view_dirty {
            return;
        }
        let q = self.search.trim().to_lowercase();
        self.view = self
            .headers
            .iter()
            .enumerate()
            .filter(|(_, h)| !self.only_unread || !h.seen || Some((h.acc, h.uid)) == self.selected)
            .filter(|(_, h)| {
                q.is_empty()
                    || h.subject.to_lowercase().contains(&q)
                    || h.from.to_lowercase().contains(&q)
                    || h.from_email.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        self.view_dirty = false;
    }

    fn row_h(&self) -> f32 {
        if self.prefs.compact {
            34.0
        } else {
            64.0
        }
    }

    // ---------- Tastatur & Drag-and-Drop ----------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.memory(|m| m.focused().is_some());
        let cmd = Modifiers::COMMAND;
        let shift_cmd = Modifiers::COMMAND | Modifiers::SHIFT;
        let mut act: Vec<&str> = vec![];
        let live = self.live_used;
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.live.focus = false; // Klick in Rivet selbst (Klicks in die Mail sieht egui nicht)
        }
        let web_focus = live && self.live.focus && !typing;
        ctx.input_mut(|i| {
            if web_focus {
                // Kopieren/Alles auswählen gelten der Mail, wenn zuletzt dort geklickt wurde
                if i.events.iter().any(|e| matches!(e, egui::Event::Copy)) {
                    i.events.retain(|e| !matches!(e, egui::Event::Copy));
                    act.push("web_copy");
                }
                if i.consume_key(cmd, Key::A) {
                    act.push("web_all");
                }
                if i.consume_key(cmd, Key::F) {
                    act.push("web_find");
                }
            }
            if live {
                if i.consume_key(cmd, Key::P) {
                    act.push("web_print");
                }
                if i.consume_key(Modifiers::SHIFT, Key::F3) {
                    act.push("web_prev");
                } else if i.consume_key(Modifiers::NONE, Key::F3) {
                    act.push("web_next");
                }
                if !typing {
                    for (k, a) in [(Key::PageDown, "page_down"), (Key::Space, "page_down"), (Key::PageUp, "page_up"), (Key::Home, "home"), (Key::End, "end")] {
                        if i.consume_key(Modifiers::NONE, k) {
                            act.push(a);
                        }
                    }
                }
            }
            if i.consume_key(cmd, Key::U) {
                act.push("source");
            }
            if i.consume_key(cmd, Key::N) {
                act.push("new");
            }
            if i.consume_key(shift_cmd, Key::R) {
                act.push("all");
            } else if i.consume_key(cmd, Key::R) {
                act.push("reply");
            }
            if i.consume_key(cmd, Key::L) {
                act.push("fwd");
            }
            if i.consume_key(cmd, Key::F) {
                act.push("search");
            }
            if i.consume_key(cmd, Key::Comma) {
                act.push("settings");
            }
            if i.consume_key(Modifiers::NONE, Key::F5) {
                act.push("refresh");
            }
            if !typing {
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) || i.consume_key(Modifiers::NONE, Key::J) {
                    act.push("down");
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) || i.consume_key(Modifiers::NONE, Key::K) {
                    act.push("up");
                }
                if i.consume_key(Modifiers::NONE, Key::Delete) {
                    act.push("delete");
                }
                if i.consume_key(Modifiers::NONE, Key::U) {
                    act.push("unread");
                }
                if i.consume_key(cmd, Key::A) {
                    act.push("select_all");
                }
            }
        });
        for a in act {
            match a {
                "web_copy" => self.live.copy(),
                "web_all" => self.live.select_all(),
                "web_print" => self.live.print(),
                "web_find" => {
                    self.find.get_or_insert_with(String::new);
                    self.find_focus = true;
                }
                "web_next" | "web_prev" => {
                    if let Some(f) = self.find.clone() {
                        self.live.find(&f, a == "web_prev");
                    }
                }
                "page_down" | "page_up" | "home" | "end" => self.live.scroll(a),
                "new" => self.new_mail(),
                "reply" => self.selected.into_iter().for_each(|u| self.respond(u, Kind::Reply)),
                "all" => self.selected.into_iter().for_each(|u| self.respond(u, Kind::ReplyAll)),
                "fwd" => self.selected.into_iter().for_each(|u| self.respond(u, Kind::Forward)),
                "search" => self.focus_search = true,
                "settings" => {
                    self.confirm_remove = false;
                    self.settings = Some(SettingsTab::Look);
                }
                "refresh" => self.refresh_view(),
                "down" => self.move_selection(1),
                "select_all" if !self.view.is_empty() => {
                    self.marked = self.view.iter().map(|&i| (self.headers[i].acc, self.headers[i].uid)).collect();
                    if self.selected.is_none() {
                        self.selected = self.marked.first().copied();
                    }
                }
                "up" => self.move_selection(-1),
                "delete" => self.confirm_delete = Some(self.picked()).filter(|v| !v.is_empty()),
                "source" => {
                    if let Some(m) = self.selected.and_then(|u| self.bodies.get(&u)) {
                        self.source = Some((m.subject.clone(), m.raw.clone()));
                    }
                }
                "unread" => self.toggle_seen_picked(),
                _ => {}
            }
        }
        // Zoom (Strg +/-) merken
        let z = ctx.zoom_factor();
        if (z - self.prefs.zoom).abs() > 0.001 {
            self.prefs.zoom = z;
            config::save_prefs(&self.prefs);
        }
    }

    /// Beim Ziehen von Mails: Karte am Mauszeiger (Betreff bzw. Anzahl, gestapelt), blendet ein
    fn drag_preview(&self, ctx: &egui::Context) {
        let payload = egui::DragAndDrop::payload::<MailDrag>(ctx);
        let k = ctx.animate_bool_with_time(Id::unique("mail-drag"), payload.is_some(), 0.15);
        let (Some(d), Some(pos)) = (payload, ctx.pointer_latest_pos()) else { return };
        if k <= 0.0 || d.0.is_empty() {
            return;
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        let t = self.theme;
        let n = d.0.len();
        let text = if n == 1 {
            self.headers.iter().find(|h| (h.acc, h.uid) == d.0[0]).map(|h| if h.subject.is_empty() { "(kein Betreff)".to_string() } else { h.subject.clone() }).unwrap_or_default()
        } else {
            format!("{n} Nachrichten")
        };
        let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::unique("mail-drag-layer")));
        let a = |c: Color32| c.gamma_multiply(k);
        let galley = p.layout_no_wrap(text, FontId::proportional(13.5), a(t.text));
        let w = (galley.size().x + 52.0).clamp(140.0, 320.0);
        // schwebt leicht hinein (8 px Versatz → Endposition)
        let r = Rect::from_min_size(pos + Vec2::new(14.0, 10.0 + 8.0 * (1.0 - k)), Vec2::new(w, 36.0));
        let back = (n > 1).then_some(if n > 2 { 2 } else { 1 }).unwrap_or(0);
        for i in (1..=back).rev() {
            let o = Vec2::splat(4.0 * i as f32);
            p.rect(r.translate(o), 8.0, a(t.surface), Stroke::new(1.0, a(t.border)), egui::StrokeKind::Inside);
        }
        p.add(egui::epaint::RectShape::filled(r.expand(4.0).translate(Vec2::new(0.0, 3.0)), 12.0, Color32::from_black_alpha((60.0 * k) as u8)).with_blur_width(10.0));
        p.rect(r, 8.0, a(t.bg), Stroke::new(1.5, a(t.accent)), egui::StrokeKind::Inside);
        p.text(r.left_center() + Vec2::new(14.0, 0.0), Align2::LEFT_CENTER, if n == 1 { ic::ENVELOPE_SIMPLE } else { ic::STACK }, FontId::proportional(16.0), a(t.accent));
        let clip = r.shrink2(Vec2::new(10.0, 0.0));
        p.with_clip_rect(clip).galley(Pos2::new(r.left() + 38.0, r.center().y - galley.size().y / 2.0), galley, a(t.text));
    }

    fn drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() && !self.accts.is_empty() {
            self.attach(None, dropped);
        }
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering && !self.accts.is_empty() {
            let t = self.theme;
            let screen = ctx.content_rect();
            let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("drop")));
            p.rect_filled(screen, 0.0, Color32::from_black_alpha(150));
            let r = Rect::from_center_size(screen.center(), Vec2::new(380.0, 140.0));
            p.rect(r, 16.0, t.bg, Stroke::new(2.0, t.accent), egui::StrokeKind::Inside);
            p.text(r.center() - Vec2::new(0.0, 18.0), Align2::CENTER_CENTER, ic::PAPERCLIP, FontId::proportional(34.0), t.accent);
            p.text(
                r.center() + Vec2::new(0.0, 26.0),
                Align2::CENTER_CENTER,
                "Loslassen zum Anhängen",
                FontId::proportional(17.0),
                t.text,
            );
        }
    }

    // ---------- Zeichnen ----------

    fn header(&mut self, ui: &mut Ui) {
        let t = self.theme;
        let has_sel = self.selected.is_some();
        let one = has_sel && !self.multi_sel();
        // Kopfzeile = Titelleiste: ziehen verschiebt das Fenster, Doppelklick maximiert.
        // (zuerst angelegt, damit Knöpfe und Suchfeld darüber Vorrang haben)
        let bar = ui.interact(ui.max_rect().expand2(Vec2::new(14.0, 8.0)), ui.scope_id().with("titelleiste"), Sense::click_and_drag());
        if bar.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if bar.double_clicked() {
            let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
        }
        ui.horizontal_centered(|ui| {
            logo(ui, 26.0, &t);
            ui.add_space(4.0);
            wordmark(ui, 20.0, &t);
            ui.add_space(18.0);
            if self.accts.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| window_controls(ui, &t));
                return;
            }

            if accent_button(ui, &t, &format!("{}  Neue Nachricht", ic::PENCIL_SIMPLE_LINE)).clicked() {
                self.new_mail();
            }
            ui.add_space(6.0);
            let sel = self.selected;
            if tool(ui, ic::ARROW_BEND_UP_LEFT, "Antworten (Strg+R)", one) {
                self.respond(sel.unwrap_or_default(), Kind::Reply);
            }
            if tool(ui, ic::ARROW_BEND_DOUBLE_UP_LEFT, "Allen antworten (Strg+Umschalt+R)", one) {
                self.respond(sel.unwrap_or_default(), Kind::ReplyAll);
            }
            if tool(ui, ic::ARROW_BEND_UP_RIGHT, "Weiterleiten (Strg+L)", one) {
                self.respond(sel.unwrap_or_default(), Kind::Forward);
            }
            separator_v(ui, &t);
            if tool(ui, ic::ENVELOPE_SIMPLE, "Gelesen/Ungelesen (U)", has_sel) {
                self.toggle_seen_picked();
            }
            if tool(ui, ic::TRASH, "Löschen (Entf)", has_sel) {
                self.confirm_delete = Some(self.picked());
            }
            separator_v(ui, &t);
            if tool(ui, ic::ARROWS_CLOCKWISE, "Aktualisieren (F5)", self.accts.iter().any(|a| a.backend.is_some())) {
                self.refresh_view();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                window_controls(ui, &t);
                separator_v(ui, &t);
                let menu = ui.add(egui::Button::new(RichText::new(ic::LIST).size(18.0)).frame(false));
                egui::Popup::menu(&menu).show(|ui| {
                    ui.set_min_width(220.0);
                    if ui.button(format!("{}  Neue Nachricht", ic::PENCIL_SIMPLE_LINE)).clicked() {
                        self.new_mail();
                    }
                    ui.separator();
                    if ui.button(format!("{}  Einstellungen", ic::GEAR_SIX)).clicked() {
                        self.settings = Some(SettingsTab::Look);
                    }
                    if ui.button(format!("{}  Konten", ic::USERS)).clicked() {
                        let idx = if self.unified { 0 } else { self.acc };
                        self.open_account_settings(Some(idx));
                    }
                    if ui.button(format!("{}  Konto hinzufügen", ic::USER_PLUS)).clicked() {
                        self.open_account_settings(None);
                    }
                    if ui.button(format!("{}  Über Rivet", ic::INFO)).clicked() {
                        self.settings = Some(SettingsTab::About);
                    }
                });
                ui.add_space(8.0);
                let resp = Frame::new()
                    .fill(t.surface)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(ic::MAGNIFYING_GLASS).color(t.weak));
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.search)
                                    .hint_text("Suchen …  (Strg+F)")
                                    .frame(egui::Frame::NONE)
                                    .margin(Margin::symmetric(0, 6))
                                    .align(Align2::LEFT_CENTER)
                                    .desired_width(220.0),
                            );
                            if self.focus_search {
                                r.request_focus();
                                self.focus_search = false;
                            }
                            if r.changed() {
                                self.view_dirty = true;
                                self.list_offset = Some(0.0);
                            }
                            if !self.search.is_empty()
                                && ui.add(egui::Button::new(RichText::new(ic::X).color(t.weak)).frame(false)).clicked()
                            {
                                self.search.clear();
                                self.view_dirty = true;
                            }
                        });
                    });
                let _ = resp;
            });
        });
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let t = self.theme;
        ui.add_space(6.0);
        ui.label(RichText::new("POSTFÄCHER").size(11.0).color(t.weak).family(bold()));
        ui.add_space(2.0);
        let mut open: Option<(usize, String)> = None;
        let mut side: Option<SideAct> = None;
        let mut drop_on: Option<(Vec<Mk>, String)> = None;
        let mut unified = false;
        let multi = self.multi();
        let card_h = if multi { 20.0 + 40.0 * self.accts.len() as f32 } else { 66.0 };
        let max_h = (ui.available_height() - card_h).max(120.0);
        egui::ScrollArea::vertical().auto_shrink([false, true]).max_height(max_h).show(ui, |ui| {
            if multi {
                let r = nav_item(ui, &t, ic::TRAY, "Alle Posteingänge", self.unified, self.total_unread(), 0.0);
                if r.clicked() {
                    unified = true;
                }
                r.context_menu(|ui| {
                    if ui.button(format!("{}  Alle als gelesen markieren", ic::ENVELOPE_OPEN)).clicked() {
                        side = Some(SideAct::MarkAll(None, None, true));
                    }
                    if ui.button(format!("{}  Alle als ungelesen markieren", ic::ENVELOPE_SIMPLE)).clicked() {
                        side = Some(SideAct::MarkAll(None, None, false));
                    }
                });
            }
            for (ai, a) in self.accts.iter().enumerate() {
                if multi {
                    ui.add_space(10.0);
                    let head = ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        let (r, _) = ui.allocate_exact_size(Vec2::new(4.0, 14.0), Sense::hover());
                        ui.painter().rect_filled(r, CornerRadius::same(2), avatar_color(&a.cfg.email));
                        ui.add(egui::Label::new(RichText::new(a.cfg.email.to_uppercase()).size(10.5).color(t.weak).family(bold())).truncate());
                    });
                    head.response.interact(Sense::click()).context_menu(|ui| {
                        if ui.button(format!("{}  Neuer Ordner …", ic::FOLDER_PLUS)).clicked() {
                            side = Some(SideAct::Folder(FolderDlg { acc: ai, kind: FolderOp::New(None), text: String::new(), focus: true }));
                        }
                        if ui.button(format!("{}  Posteingang als gelesen markieren", ic::ENVELOPE_OPEN)).clicked() {
                            side = Some(SideAct::MarkAll(Some(ai), None, true));
                        }
                        if ui.button(format!("{}  Regel für dieses Konto …", ic::FUNNEL)).clicked() {
                            side = Some(SideAct::Rule(ai, None));
                        }
                    });
                    ui.add_space(2.0);
                }
                let is_cur = |name: &str| !self.unified && self.acc == ai && name == self.current;
                if a.folders.is_empty() {
                    if nav_item(ui, &t, ic::TRAY, "Posteingang", is_cur(INBOX), a.inbox_unread, 0.0).clicked() {
                        open = Some((ai, INBOX.to_string()));
                    }
                    continue;
                }
                for f in &a.folders {
                    let (icon, label) = folder_label(f);
                    // Unterordner eingerückt unter ihrem Oberordner (Reihenfolge kommt aus backend::tree_order)
                    let depth = f.depth as f32;
                    let badge = if f.role == Role::Inbox {
                        a.inbox_unread
                    } else if is_cur(&f.name) {
                        self.headers.iter().filter(|h| !h.seen).count()
                    } else {
                        0
                    };
                    let badge = if matches!(f.role, Role::Sent | Role::Trash | Role::Drafts) { 0 } else { badge };
                    let r = nav_item(ui, &t, icon, &label, is_cur(&f.name), badge, depth * 12.0);
                    if r.clicked() {
                        open = Some((ai, f.name.clone()));
                    }
                    // Mail hierher ziehen = verschieben (nur innerhalb des Kontos)
                    // Ziel beim Darüberziehen sanft hervorheben
                    let over = r.dnd_hover_payload::<MailDrag>().is_some_and(|d| d.0.first().is_some_and(|m| m.0 == ai));
                    let k = ui.ctx().animate_bool_with_time(r.id.with("drop"), over, 0.12);
                    if k > 0.0 {
                        let rr = r.rect.expand(2.0 * k);
                        ui.painter().rect_filled(rr, 8.0, t.accent_a((40.0 * k) as u8));
                        ui.painter().rect_stroke(rr, 8.0, Stroke::new(2.0, t.accent_a((255.0 * k) as u8)), egui::StrokeKind::Inside);
                    }
                    if let Some(d) = r.dnd_release_payload::<MailDrag>().filter(|d| d.0.first().is_some_and(|m| m.0 == ai)) {
                        drop_on = Some((d.0.clone(), f.name.clone()));
                    }
                    let own = f.role == Role::Other;
                    r.context_menu(|ui| {
                        if ui.button(format!("{}  Alle als gelesen markieren", ic::ENVELOPE_OPEN)).clicked() {
                            side = Some(SideAct::MarkAll(Some(ai), Some(f.name.clone()), true));
                        }
                        if ui.button(format!("{}  Alle als ungelesen markieren", ic::ENVELOPE_SIMPLE)).clicked() {
                            side = Some(SideAct::MarkAll(Some(ai), Some(f.name.clone()), false));
                        }
                        ui.separator();
                        let rule_target = (!matches!(f.role, Role::Inbox | Role::Sent | Role::Drafts | Role::Trash)).then(|| f.name.clone());
                        let rule_label = if rule_target.is_some() { "Regel: hierher einsortieren …" } else { "Regel erstellen …" };
                        if ui.button(format!("{}  {rule_label}", ic::FUNNEL)).clicked() {
                            side = Some(SideAct::Rule(ai, rule_target));
                        }
                        ui.separator();
                        if ui.button(format!("{}  Unterordner anlegen …", ic::FOLDER_PLUS)).clicked() {
                            side = Some(SideAct::Folder(FolderDlg { acc: ai, kind: FolderOp::New(Some(f.name.clone())), text: String::new(), focus: true }));
                        }
                        if ui.button(format!("{}  Neuer Ordner …", ic::PLUS)).clicked() {
                            side = Some(SideAct::Folder(FolderDlg { acc: ai, kind: FolderOp::New(None), text: String::new(), focus: true }));
                        }
                        if own {
                            if ui.button(format!("{}  Umbenennen …", ic::PENCIL_SIMPLE)).clicked() {
                                side = Some(SideAct::Folder(FolderDlg { acc: ai, kind: FolderOp::Rename(f.name.clone()), text: f.leaf().to_string(), focus: true }));
                            }
                            if ui.button(RichText::new(format!("{}  Ordner löschen …", ic::TRASH)).color(t.danger)).clicked() {
                                side = Some(SideAct::Folder(FolderDlg { acc: ai, kind: FolderOp::Delete(f.name.clone()), text: String::new(), focus: false }));
                            }
                        }
                    });
                }
                let r = ui.add(egui::Button::new(RichText::new(format!("{}  Neuer Ordner", ic::PLUS)).size(12.5).color(t.weak)).frame(false));
                if r.on_hover_text("Ordner zum Sortieren anlegen").clicked() {
                    side = Some(SideAct::Folder(FolderDlg { acc: ai, kind: FolderOp::New(None), text: String::new(), focus: true }));
                }
            }
            // freie Fläche darunter: allgemeines Menü
            let h = ui.available_height().max(40.0);
            let (_, rest) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::click());
            let acc0 = if self.unified { self.default_acc() } else { self.acc };
            rest.context_menu(|ui| {
                if !self.accts.is_empty() && ui.button(format!("{}  Neuer Ordner …", ic::FOLDER_PLUS)).clicked() {
                    side = Some(SideAct::Folder(FolderDlg { acc: acc0, kind: FolderOp::New(None), text: String::new(), focus: true }));
                }
                if !self.accts.is_empty() && ui.button(format!("{}  Alle Posteingänge als gelesen markieren", ic::ENVELOPE_OPEN)).clicked() {
                    side = Some(SideAct::MarkAll(None, None, true));
                }
                if ui.button(format!("{}  Regeln verwalten …", ic::FUNNEL)).clicked() {
                    side = Some(SideAct::Rules);
                }
            });
        });
        match side {
            Some(SideAct::Folder(d)) => self.folder_dlg = Some(d),
            Some(SideAct::MarkAll(acc, folder, seen)) => self.mark_all(acc, folder, seen),
            Some(SideAct::Rule(acc, target)) => self.rule_for_folder(acc, target),
            Some(SideAct::Rules) => self.settings = Some(SettingsTab::Rules),
            None => {}
        }
        if let Some((mks, f)) = drop_on {
            self.move_to(&mks, f);
        }
        if unified {
            self.open_unified();
        }
        if let Some((a, f)) = open {
            self.open_folder(a, f);
        }

        // Kontokarten unten (von unten nach oben)
        let mut edit = None;
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(4.0);
            if self.accts.is_empty() {
                if accent_button(ui, &t, &format!("{}  Konto einrichten", ic::PLUGS_CONNECTED)).clicked() {
                    edit = Some(None);
                }
                return;
            }
            let size = if multi { 26.0 } else { 32.0 };
            for (i, a) in self.accts.iter().enumerate().rev() {
                let (dot, text) = match (a.conn, a.push) {
                    (Conn::Online, true) => (t.ok, "Verbunden · Push aktiv"),
                    (Conn::Online, false) => (t.ok, "Verbunden"),
                    (Conn::Connecting, _) => (t.accent, "Verbinde …"),
                    (Conn::Failed, _) => (t.danger, "Keine Verbindung"),
                    (Conn::Off, _) => (t.weak, "Getrennt"),
                };
                let (rect, r) = ui.allocate_exact_size(Vec2::new(ui.available_width(), if multi { 38.0 } else { 44.0 }), Sense::click());
                if r.hovered() {
                    ui.painter().rect_filled(rect.expand2(Vec2::new(2.0, 1.0)), 8.0, t.text_a(10));
                }
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)), |ui| {
                        let name = a.name();
                        avatar(ui, &name, &a.cfg.email, size);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(egui::Label::new(RichText::new(&name).family(bold()).size(if multi { 13.0 } else { 14.0 })).truncate());
                            ui.horizontal(|ui| {
                                let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                                ui.painter().circle_filled(rect.center(), 3.5, dot);
                                ui.label(RichText::new(text).size(11.5).color(t.weak));
                            });
                        });
                    });
                if r.on_hover_text(format!("{} – Einstellungen", a.cfg.email)).clicked() {
                    edit = Some(Some(i));
                }
                ui.add_space(2.0);
            }
            ui.separator();
        });
        if let Some(idx) = edit {
            self.open_account_settings(idx);
        }
    }
    fn list(&mut self, ui: &mut Ui) {
        let t = self.theme;
        self.rebuild_view();
        Frame::new().inner_margin(Margin { left: 14, right: 10, top: 10, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                let name = if self.unified {
                    "Alle Posteingänge".to_string()
                } else {
                    let base = self
                        .accts
                        .get(self.acc)
                        .and_then(|a| a.folders.iter().find(|f| f.name == self.current))
                        .map(|f| folder_label(f).1)
                        .unwrap_or_else(|| if self.current.eq_ignore_ascii_case(INBOX) { "Posteingang".into() } else { mime::decode_utf7(&self.current) });
                    base
                };
                ui.label(RichText::new(name).size(18.0).family(bold()));
                ui.label(RichText::new(format!("{}", self.view.len())).color(t.weak));
                if self.multi() && !self.unified {
                    if let Some(a) = self.accts.get(self.acc) {
                        ui.add(egui::Label::new(RichText::new(&a.cfg.email).size(12.0).color(t.weak)).truncate());
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if chip(ui, &t, "Ungelesen", self.only_unread).clicked() {
                        self.only_unread = true;
                        self.view_dirty = true;
                        self.list_offset = Some(0.0);
                    }
                    if chip(ui, &t, "Alle", !self.only_unread).clicked() {
                        self.only_unread = false;
                        self.view_dirty = true;
                    }
                });
            });
        });
        ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, t.border));
        self.rebuild_view();

        if self.view.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                let (icon, txt) = if self.accts.is_empty() {
                    (ic::PLUGS_CONNECTED, "Noch kein Konto eingerichtet")
                } else if self.headers.is_empty() && !self.any_conn(Conn::Online) {
                    (ic::CIRCLE_NOTCH, "Lade Nachrichten …")
                } else if !self.search.is_empty() {
                    (ic::MAGNIFYING_GLASS, "Keine Treffer")
                } else {
                    (ic::TRAY, "Keine Nachrichten")
                };
                ui.label(RichText::new(icon).size(36.0).color(t.weak));
                ui.label(RichText::new(txt).color(t.weak));
            });
            return;
        }

        let rh = self.row_h();
        let mut sa = egui::ScrollArea::vertical().id_salt("msglist").auto_shrink([false, false]);
        if let Some(o) = self.list_offset.take() {
            sa = sa.vertical_scroll_offset(o);
        }
        let mut clicked: Option<(Mk, Modifiers)> = None;
        let mut action: Option<(Vec<Mk>, &str)> = None;
        let mut move_req: Option<(Vec<Mk>, String)> = None;
        let mods = ui.input(|i| i.modifiers);
        let dragging = egui::DragAndDrop::payload::<MailDrag>(ui.ctx());
        // im gemeinsamen Posteingang: Farbstreifen des Kontos
        let stripes: Vec<Color32> = if self.unified && self.multi() { self.accts.iter().map(|a| avatar_color(&a.cfg.email)).collect() } else { vec![] };
        let out = sa.show_rows(ui, rh, self.view.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for vi in range {
                let h = &self.headers[self.view[vi]];
                let uid = (h.acc, h.uid);
                let in_multi = self.marked.contains(&uid);
                let sel = if self.marked.is_empty() { Some(uid) == self.selected } else { in_multi };
                // Rechtsklick/Ziehen auf eine markierte Zeile wirkt auf alle markierten
                let group: Vec<Mk> = if in_multi && self.multi_sel() { self.marked.clone() } else { vec![uid] };
                let resp = message_row(ui, &t, h, sel, self.prefs.compact, rh).interact(Sense::click_and_drag());
                // gezogene Zeilen abdunkeln, damit man sieht, was gerade mitgenommen wird
                if dragging.as_ref().is_some_and(|d| d.0.contains(&uid)) {
                    ui.painter().rect_filled(resp.rect.shrink2(Vec2::new(6.0, 2.0)), 8.0, t.bg.gamma_multiply(0.55));
                }
                if resp.dragged() {
                    let same: Vec<Mk> = group.iter().copied().filter(|m| m.0 == uid.0).collect();
                    resp.dnd_set_drag_payload(MailDrag(same));
                }
                if let Some(&c) = stripes.get(h.acc) {
                    let r = resp.rect.shrink2(Vec2::new(6.0, 2.0));
                    ui.painter().rect_filled(Rect::from_min_size(r.min + Vec2::new(0.0, 8.0), Vec2::new(3.0, r.height() - 16.0)), CornerRadius::same(2), c);
                }
                if resp.clicked() {
                    clicked = Some((uid, mods));
                }
                let seen = h.seen;
                let n = group.len();
                resp.context_menu(|ui| {
                    if n > 1 {
                        ui.label(RichText::new(format!("{n} Nachrichten")).size(12.0).color(t.weak));
                        if ui.button(format!("{}  Als gelesen markieren", ic::ENVELOPE_OPEN)).clicked() {
                            action = Some((group.clone(), "read"));
                        }
                        if ui.button(format!("{}  Als ungelesen markieren", ic::ENVELOPE_SIMPLE)).clicked() {
                            action = Some((group.clone(), "unread"));
                        }
                    } else {
                        if ui.button(format!("{}  Antworten", ic::ARROW_BEND_UP_LEFT)).clicked() {
                            action = Some((group.clone(), "reply"));
                        }
                        if ui.button(format!("{}  Allen antworten", ic::ARROW_BEND_DOUBLE_UP_LEFT)).clicked() {
                            action = Some((group.clone(), "all"));
                        }
                        if ui.button(format!("{}  Weiterleiten", ic::ARROW_BEND_UP_RIGHT)).clicked() {
                            action = Some((group.clone(), "fwd"));
                        }
                        ui.separator();
                        let l = if seen { "Als ungelesen markieren" } else { "Als gelesen markieren" };
                        if ui.button(format!("{}  {l}", ic::ENVELOPE_SIMPLE)).clicked() {
                            action = Some((group.clone(), "seen"));
                        }
                    }
                    let here = if self.unified { INBOX.to_string() } else { self.current.clone() };
                    let targets: Vec<(String, String)> = self
                        .accts
                        .get(uid.0)
                        .map(|a| a.folders.iter().filter(|f| f.name != here && f.role != Role::Trash).map(|f| (f.name.clone(), format!("{}{}", "      ".repeat(f.depth as usize), folder_label(f).1))).collect())
                        .unwrap_or_default();
                    // Verschieben geht nur innerhalb eines Kontos
                    if !targets.is_empty() && group.iter().all(|m| m.0 == uid.0) {
                        ui.menu_button(format!("{}  Verschieben nach", ic::FOLDER_SIMPLE), |ui| {
                            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                                for (name, label) in &targets {
                                    if ui.button(label).clicked() {
                                        move_req = Some((group.clone(), name.clone()));
                                    }
                                }
                            });
                        });
                    }
                    if n == 1 && ui.button(format!("{}  Regel erstellen …", ic::FUNNEL)).clicked() {
                        action = Some((group.clone(), "rule"));
                    }
                    if ui.button(RichText::new(format!("{}  Löschen", ic::TRASH)).color(t.danger)).clicked() {
                        action = Some((group.clone(), "delete"));
                    }
                });
            }
        });
        self.list_view_h = out.inner_rect.height();
        self.list_scroll = out.state.clamped_offset().y;
        if let Some((u, m)) = clicked {
            self.click_row(u, m);
        }
        if let Some((g, f)) = move_req {
            self.move_to(&g, f);
        }
        if let Some((g, a)) = action {
            let u = g[0];
            match a {
                "reply" => self.respond(u, Kind::Reply),
                "all" => self.respond(u, Kind::ReplyAll),
                "fwd" => self.respond(u, Kind::Forward),
                "seen" => self.toggle_seen(u),
                "read" => self.set_seen(&g, true),
                "unread" => self.set_seen(&g, false),
                "rule" => self.rule_from_mail(u),
                "delete" => self.confirm_delete = Some(g),
                _ => {}
            }
        }
    }

    fn reader(&mut self, ui: &mut Ui) {
        let t = self.theme;
        if self.multi_sel() {
            let n = self.marked.len();
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 2.0 - 80.0);
                ui.label(RichText::new(ic::STACK).size(44.0).color(t.weak));
                ui.label(RichText::new(format!("{n} Nachrichten ausgewählt")).size(17.0).family(bold()));
                ui.label(RichText::new("Strg+Klick: einzeln dazu/weg · Umschalt+Klick: Bereich").size(12.0).color(t.weak));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let w = 3.0 * 150.0;
                    ui.add_space((ui.available_width() - w).max(0.0) / 2.0);
                    let p = self.picked();
                    if ui.button(format!("{}  Als gelesen", ic::ENVELOPE_OPEN)).clicked() {
                        self.set_seen(&p, true);
                    }
                    if ui.button(format!("{}  Als ungelesen", ic::ENVELOPE_SIMPLE)).clicked() {
                        self.set_seen(&p, false);
                    }
                    if ui.button(RichText::new(format!("{}  Löschen", ic::TRASH)).color(t.danger)).clicked() {
                        self.confirm_delete = Some(p);
                    }
                });
            });
            return;
        }
        let Some(mk) = self.selected else {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() / 2.0 - 70.0);
                    logo_mono(ui, 72.0, t.text_a(40));
                    ui.add_space(10.0);
                    ui.label(RichText::new("Keine Nachricht ausgewählt").color(t.weak));
                    ui.label(RichText::new("↑ ↓ blättern · Strg+N neue Nachricht").size(12.0).color(t.text_a(90)));
                });
            });
            return;
        };
        let (acc, uid) = mk;
        let Some(m) = self.bodies.get(&mk).cloned() else {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
            return;
        };
        let mut act: Option<&str> = None;
        let mut link_clicked: Option<String> = None;
        egui::ScrollArea::vertical().id_salt(("reader", acc, uid)).auto_shrink([false, false]).show(ui, |ui| {
            Frame::new().inner_margin(Margin { left: 28, right: 28, top: 22, bottom: 28 }).show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(900.0));
                ui.add(egui::Label::new(RichText::new(if m.subject.is_empty() { "(kein Betreff)" } else { &m.subject }).size(22.0).family(bold())).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let first = m.from.first().cloned().unwrap_or_default();
                    avatar(ui, &first.short(), &first.email, 40.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(first.short()).family(bold()));
                            if first.name.is_some() {
                                ui.label(RichText::new(format!("<{}>", first.email)).color(t.weak).size(13.0));
                            }
                        });
                        let mut to = format!("An: {}", mime::join_display(&m.to));
                        if !m.cc.is_empty() {
                            to.push_str(&format!("   Cc: {}", mime::join_display(&m.cc)));
                        }
                        ui.add(egui::Label::new(RichText::new(to).size(12.5).color(t.weak)).truncate());
                        ui.label(RichText::new(&m.date).size(12.5).color(t.weak));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        if tool(ui, ic::FILE_CODE, "Quelltext anzeigen (Strg+U)", true) {
                            act = Some("source");
                        }
                        if tool(ui, ic::TRASH, "Löschen", true) {
                            act = Some("delete");
                        }
                        if tool(ui, ic::ARROW_BEND_UP_RIGHT, "Weiterleiten", true) {
                            act = Some("fwd");
                        }
                        if tool(ui, ic::ARROW_BEND_DOUBLE_UP_LEFT, "Allen antworten", true) {
                            act = Some("all");
                        }
                        if tool(ui, ic::ARROW_BEND_UP_LEFT, "Antworten", true) {
                            act = Some("reply");
                        }
                    });
                });

                if !m.attachments.is_empty() {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{}  {} Anhang{}", ic::PAPERCLIP, m.attachments.len(), if m.attachments.len() == 1 { "" } else { "änge" }))
                                .color(t.weak)
                                .size(12.5),
                        );
                        if m.attachments.len() > 1 && ui.add(egui::Button::new(RichText::new(format!("{} Alle speichern", ic::DOWNLOAD_SIMPLE)).size(12.5)).frame(false)).clicked() {
                            act = Some("saveall");
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        for (i, a) in m.attachments.iter().enumerate() {
                            match attachment_chip(ui, &t, a) {
                                ChipAct::Open => self.open_attachment(uid, &m.attachments[i]),
                                ChipAct::Save => self.save_attachment(&m.attachments[i]),
                                ChipAct::None => {}
                            }
                        }
                    });
                }
                ui.add_space(14.0);
                ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, t.border));
                ui.add_space(12.0);
                let key = (self.view_key(acc), uid);
                match m.html.clone() {
                    Some(doc) => {
                        let as_text = self.text_view.contains(&key);
                        let allow = self.prefs.remote_images || self.remote_ok.contains(&key);
                        let live = !as_text && self.live.active() && m.html_src.is_some();
                        ui.horizontal(|ui| {
                            if !as_text && doc.remote_images + m.remote_extras > 0 && !allow {
                                let n = doc.remote_images + m.remote_extras;
                                ui.label(RichText::new(format!("{}  {n} externe{} Bild{} blockiert", ic::SHIELD_CHECK, if n == 1 { "s" } else { "" }, if n == 1 { "" } else { "er" })).size(12.5).color(t.weak))
                                    .on_hover_text("Externe Bilder verraten dem Absender, wann und wo du die Mail liest.");
                                if ui.small_button("Laden").on_hover_text("Bilder dieser Nachricht aus dem Internet laden").clicked() {
                                    act = Some("images");
                                }
                                if ui.small_button("Immer laden").on_hover_text("Auch für künftige Mails (abschaltbar in den Einstellungen)").clicked() {
                                    act = Some("images_always");
                                }
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.selectable_label(as_text, RichText::new("Text").size(12.5)).on_hover_text("Nur den Textteil anzeigen").clicked() {
                                    act = Some("as_text");
                                }
                                if ui.selectable_label(!as_text, RichText::new("HTML").size(12.5)).on_hover_text("Formatierte Ansicht").clicked() {
                                    act = Some("as_html");
                                }
                                if live {
                                    ui.add_space(6.0);
                                    if tool(ui, ic::PRINTER, "Drucken (Strg+P)", true) {
                                        act = Some("print");
                                    }
                                    if tool(ui, ic::MAGNIFYING_GLASS, "In Nachricht suchen (Strg+F nach Klick in die Mail, F3 weiter)", true) {
                                        act = Some("find");
                                    }
                                }
                            });
                        });
                        if live {
                            self.find_bar(ui);
                        }
                        ui.add_space(10.0);
                        if as_text {
                            body_view(ui, &t, &m.body);
                        } else if live {
                            // echte WebKit-Ansicht: füllt den Rest des Lesebereichs und scrollt selbst
                            let top = ui.cursor().top();
                            let h = (ui.clip_rect().bottom() - top - 30.0).max(240.0);
                            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
                            let src = m.html_src.clone().unwrap_or_else(|| Arc::from(""));
                            let wkey: web::Key = (self.view_key(acc), uid, allow);
                            self.live.show(ui, &wkey, rect, || web::prepare(&src, &m.inline, allow));
                            self.live_used = true;
                        } else {
                            match self.web_view(ui, acc, uid, &m, allow) {
                                Some(link) => link_clicked = link,
                                // WebKit fehlt, ist noch beschäftigt oder scheiterte: eingebauter Renderer
                                None => {
                                    if let Some(link) = self.html_view(ui, acc, uid, &m, &doc, allow) {
                                        link_clicked = Some(link);
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        ui.add_space(4.0);
                        body_view(ui, &t, &m.body);
                    }
                }
            });
        });
        if let Some(l) = link_clicked {
            self.open_link(&l);
        }
        match act {
            Some("reply") => self.respond(mk, Kind::Reply),
            Some("all") => self.respond(mk, Kind::ReplyAll),
            Some("fwd") => self.respond(mk, Kind::Forward),
            Some("delete") => self.confirm_delete = Some(vec![mk]),
            Some("images") => {
                self.remote_ok.insert((self.view_key(acc), uid));
            }
            Some("images_always") => {
                self.prefs.remote_images = true;
                config::save_prefs(&self.prefs);
            }
            Some("as_text") => {
                self.text_view.insert((self.view_key(acc), uid));
            }
            Some("as_html") => {
                self.text_view.remove(&(self.view_key(acc), uid));
            }
            Some("saveall") => self.save_all(&m.attachments),
            Some("print") => self.live.print(),
            Some("source") => self.source = Some((m.subject.clone(), m.raw.clone())),
            Some("find") => {
                if self.find.is_some() {
                    self.find = None;
                    self.live.find("", false);
                } else {
                    self.find = Some(String::new());
                    self.find_focus = true;
                }
            }
            _ => {}
        }
    }

    fn statusbar(&mut self, ui: &mut Ui) {
        let t = self.theme;
        ui.horizontal_centered(|ui| {
            let color = if self.status_err { t.danger } else { t.weak };
            if self.status_err {
                ui.label(RichText::new(ic::WARNING_CIRCLE).color(t.danger));
            } else if self.any_conn(Conn::Connecting) || self.loading.is_some() {
                ui.add(egui::Spinner::new().size(12.0).color(t.accent));
            }
            match &self.live.hover {
                Some(link) => {
                    ui.add(egui::Label::new(RichText::new(format!("{}  {link}", ic::LINK_SIMPLE)).size(12.0).color(t.text)).truncate());
                }
                None => {
                    ui.add(egui::Label::new(RichText::new(&self.status).size(12.0).color(color)).truncate());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.accts.iter().any(|a| a.push) {
                    ui.label(RichText::new(format!("{} Push", ic::BELL_RINGING)).size(12.0).color(t.weak))
                        .on_hover_text("Neue Mails kommen sofort an (IMAP IDLE)");
                }
            });
        });
    }

    fn composer_windows(&mut self, ctx: &egui::Context) {
        let t = self.theme;
        let mut send = None;
        let mut pick = None;
        let mut close = None;
        let n = self.composers.len();
        let senders: Vec<String> = self.accts.iter().map(|a| format!("{} <{}>", a.name(), a.cfg.email)).collect();
        let sigs: Vec<String> = self.accts.iter().map(|a| smtp::signature(&a.cfg)).collect();
        for (idx, c) in self.composers.iter_mut().enumerate() {
            let title = if c.draft.subject.trim().is_empty() { "Neue Nachricht".to_string() } else { c.draft.subject.clone() };
            let offset = (idx as f32) * 28.0;
            app_window(ctx, RichText::new(format!("{}  {title}", ic::PENCIL_SIMPLE_LINE)).family(bold()), Id::unique(("composer", c.id)), offset)
                .show(ctx, |ui| {
                    ui.set_min_height(ui.available_height()); // feste Fensterhöhe, auch bei wenig Inhalt
                    ui.add_enabled_ui(!c.sending, |ui| {
                        let field = |ui: &mut Ui, label: &str, v: &mut String, focus: bool| {
                            ui.horizontal(|ui| {
                                ui.add_sized([64.0, 24.0], egui::Label::new(RichText::new(label).color(t.weak)));
                                let r = ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(v).margin(Margin::symmetric(8, 5)));
                                if focus {
                                    r.request_focus();
                                }
                            });
                        };
                        if senders.len() > 1 {
                            ui.horizontal(|ui| {
                                ui.add_sized([64.0, 24.0], egui::Label::new(RichText::new("Von").color(t.weak)));
                                let before = c.acc;
                                egui::ComboBox::from_id_salt(("von", c.id))
                                    .width(ui.available_width() - 4.0)
                                    .selected_text(senders.get(c.acc).cloned().unwrap_or_default())
                                    .show_ui(ui, |ui| {
                                        for (i, s) in senders.iter().enumerate() {
                                            ui.selectable_value(&mut c.acc, i, s);
                                        }
                                    });
                                // Signatur des bisherigen Absenders gegen die des neuen tauschen
                                if c.acc != before {
                                    let (old, new) = (&sigs[before.min(sigs.len() - 1)], &sigs[c.acc]);
                                    if !old.is_empty() && c.draft.body.contains(old.as_str()) {
                                        c.draft.body = c.draft.body.replacen(old.as_str(), new, 1);
                                    } else if old.is_empty() && !new.is_empty() && !c.draft.body.contains(new.as_str()) {
                                        c.draft.body.push_str(new);
                                    }
                                }
                            });
                        }
                        let focus_to = c.focus_first && c.draft.to.is_empty();
                        // Von rechts aufbauen: erst der Knopf, dann bekommt das Feld exakt den Rest.
                        // (Eine geschätzte Knopfbreite ließ die Zeile breiter als das Fenster werden,
                        // und egui vergrößerte das Fenster daraufhin in jedem Bild.)
                        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 28.0), Layout::right_to_left(Align::Center), |ui| {
                            if ui.selectable_label(c.show_cc, "Cc/Bcc").clicked() {
                                c.show_cc = !c.show_cc;
                            }
                            let w = ui.available_width() - 64.0 - ui.spacing().item_spacing.x;
                            let r = ui.add_sized([w.max(80.0), 28.0], egui::TextEdit::singleline(&mut c.draft.to).margin(Margin::symmetric(8, 5)).hint_text("name@beispiel.de, …"));
                            if focus_to {
                                r.request_focus();
                            }
                            ui.add_sized([64.0, 24.0], egui::Label::new(RichText::new("An").color(t.weak)));
                        });
                        if c.show_cc {
                            field(ui, "Cc", &mut c.draft.cc, false);
                            field(ui, "Bcc", &mut c.draft.bcc, false);
                        }
                        field(ui, "Betreff", &mut c.draft.subject, false);
                        ui.add_space(4.0);

                        let bottom_h = 48.0 + if c.draft.attachments.is_empty() { 0.0 } else { 40.0 } + if c.error.is_some() { 26.0 } else { 0.0 };
                        egui::ScrollArea::vertical().id_salt(("body", c.id)).max_height((ui.available_height() - bottom_h).max(80.0)).show(ui, |ui| {
                            let r = ui.add_sized(
                                [ui.available_width(), (ui.available_height()).max(160.0)],
                                egui::TextEdit::multiline(&mut c.draft.body).margin(Margin::same(10)).lock_focus(true),
                            );
                            if c.focus_first && !focus_to {
                                r.request_focus();
                                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), r.id) {
                                    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(0))));
                                    st.store(ui.ctx(), r.id);
                                }
                            }
                        });
                        c.focus_first = false;

                        if !c.draft.attachments.is_empty() {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let mut remove = None;
                                for (i, a) in c.draft.attachments.iter().enumerate() {
                                    Frame::new()
                                        .fill(t.surface)
                                        .stroke(Stroke::new(1.0, t.border))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::symmetric(8, 4))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new(file_icon_for_name(&a.name())).color(t.accent));
                                                ui.label(a.name());
                                                ui.label(RichText::new(mime::human_size(a.size() as usize)).size(11.5).color(t.weak));
                                                if ui.add(egui::Button::new(RichText::new(ic::X).color(t.weak)).frame(false)).on_hover_text("Entfernen").clicked() {
                                                    remove = Some(i);
                                                }
                                            });
                                        });
                                }
                                if let Some(i) = remove {
                                    c.draft.attachments.remove(i);
                                }
                            });
                        }
                        if let Some(e) = &c.error {
                            ui.add(egui::Label::new(RichText::new(format!("{} {e}", ic::WARNING_CIRCLE)).color(t.danger)).wrap());
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let send_clicked = accent_button(ui, &t, &format!("{}  Senden", ic::PAPER_PLANE_RIGHT)).on_hover_text("Strg+Enter").clicked();
                            let ctrl_enter = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
                            if send_clicked || (ctrl_enter && idx + 1 == n) {
                                send = Some(c.id);
                            }
                            if ui.button(format!("{}  Anhängen", ic::PAPERCLIP)).clicked() {
                                pick = Some(c.id);
                            }
                            let total: u64 = c.draft.attachments.iter().map(|a| a.size()).sum();
                            if total > smtp::MAX_ATTACH_BYTES {
                                ui.label(RichText::new(format!("{} zu groß", mime::human_size(total as usize))).color(t.danger));
                            }
                            if c.sending {
                                ui.add(egui::Spinner::new().color(t.accent));
                                ui.label(RichText::new("Sende …").color(t.weak));
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = if c.confirm_discard { "Wirklich verwerfen?" } else { "Verwerfen" };
                                if ui.add(egui::Button::new(RichText::new(format!("{}  {label}", ic::TRASH)).color(if c.confirm_discard { t.danger } else { t.weak })).frame(false)).clicked() {
                                    if c.confirm_discard || c.draft.is_empty() || c.draft.body.trim() == smtp_sig_only(&c.draft.body) {
                                        close = Some(c.id);
                                    } else {
                                        c.confirm_discard = true;
                                    }
                                }
                            });
                        });
                    });
                });
        }
        if let Some(id) = send {
            self.send(id);
        }
        if let Some(id) = pick {
            self.pick_files(id);
        }
        if let Some(id) = close {
            self.composers.retain(|c| c.id != id);
        }
    }

    /// Quelltext der Nachricht (Kopfzeilen + MIME-Teile), wie in anderen Mailprogrammen mit Strg+U
    fn source_window(&mut self, ctx: &egui::Context) {
        const MAX_SHOWN: usize = 1 << 20;
        let Some((subject, raw)) = self.source.clone() else { return };
        let t = self.theme;
        let mut open = true;
        let mut save = false;
        let text = {
            let end = raw.len().min(MAX_SHOWN);
            String::from_utf8_lossy(&raw[..end]).into_owned()
        };
        app_window(ctx, RichText::new(format!("{}  Quelltext", ic::FILE_CODE)).family(bold()), Id::unique("source"), 0.0)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_height(ui.available_height()); // feste Fensterhöhe, auch bei wenig Inhalt
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(if subject.is_empty() { "(kein Betreff)" } else { &subject }).color(t.weak)).truncate());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(format!("{}  Speichern …", ic::DOWNLOAD_SIMPLE)).on_hover_text("Als .eml-Datei speichern").clicked() {
                            save = true;
                        }
                        if ui.button(format!("{}  Alles kopieren", ic::COPY)).clicked() {
                            ui.ctx().copy_text(String::from_utf8_lossy(&raw).into_owned());
                        }
                    });
                });
                if raw.len() > MAX_SHOWN {
                    ui.label(RichText::new("Sehr groß – angezeigt wird der Anfang, „Speichern“ sichert alles.").size(12.5).color(t.weak));
                }
                ui.add_space(6.0);
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    let mut view: &str = &text;
                    ui.add(egui::TextEdit::multiline(&mut view).font(egui::TextStyle::Monospace).desired_width(f32::INFINITY).code_editor());
                });
            });
        if save {
            let mut name: String = subject.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_')).take(60).collect();
            if name.trim().is_empty() {
                name = "nachricht".into();
            }
            self.save_file("Nachricht speichern", format!("{}.eml", name.trim()), raw.to_vec());
        }
        if !open {
            self.source = None;
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(mut tab) = self.settings else { return };
        let t = self.theme;
        let mut open = true;
        let mut save_account = false;
        let mut test = false;
        let mut prefs_changed = false;
        let mut pick: Option<Option<usize>> = None;
        let mut remove: Option<usize> = None;
        app_window(ctx, RichText::new(format!("{}  Einstellungen", ic::GEAR_SIX)).family(bold()), Id::unique("settings"), 0.0)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_min_height(ui.available_height()); // feste Fensterhöhe, auch bei wenig Inhalt
                ui.horizontal(|ui| {
                    for (k, l) in [
                        (SettingsTab::Look, "Darstellung"),
                        (SettingsTab::Account, "Konten"),
                        (SettingsTab::Rules, "Regeln"),
                        (SettingsTab::Signature, "Signatur"),
                        (SettingsTab::About, "Über"),
                    ] {
                        if chip(ui, &t, l, tab == k).clicked() {
                            tab = k;
                        }
                    }
                });
                ui.add_space(10.0);
                match tab {
                    SettingsTab::Look => {
                        ui.label(RichText::new("Farbschema").family(bold()));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for th in THEMES {
                                if theme_card(ui, th, self.prefs.theme == th.name).clicked() {
                                    self.prefs.theme = th.name.into();
                                    prefs_changed = true;
                                }
                            }
                        });
                        ui.add_space(12.0);
                        egui::Grid::new("look").num_columns(2).spacing([18.0, 10.0]).show(ui, |ui| {
                            ui.label("Größe");
                            let mut z = ctx.zoom_factor();
                            if ui.add(egui::Slider::new(&mut z, 0.75..=2.0).step_by(0.05).custom_formatter(|v, _| format!("{:.0} %", v * 100.0))).changed() {
                                ctx.set_zoom_factor(z);
                            }
                            ui.end_row();
                            ui.label("Liste");
                            if ui.checkbox(&mut self.prefs.compact, "Kompakte Zeilen").changed() {
                                prefs_changed = true;
                            }
                            ui.end_row();
                            ui.label("Lesebereich");
                            if ui.checkbox(&mut self.prefs.preview_pane, "Neben der Liste anzeigen").changed() {
                                prefs_changed = true;
                            }
                            ui.end_row();
                            ui.label("Benachrichtigungen");
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut self.prefs.notifications, "Bei neuen Mails").changed() {
                                    prefs_changed = true;
                                }
                                if ui.small_button("Testen").clicked() {
                                    desktop_notify("Rivet".into(), "So sehen Benachrichtigungen aus.".into());
                                }
                            });
                            ui.end_row();
                            ui.label("HTML-Mails");
                            if ui
                                .checkbox(&mut self.prefs.remote_images, "Externe Bilder immer laden")
                                .on_hover_text("Aus: Bilder aus dem Internet erst nach Klick auf „Laden“ – schützt vor Lesebestätigung per Zählpixel.")
                                .changed()
                            {
                                prefs_changed = true;
                            }
                            ui.end_row();
                        });
                    }
                    SettingsTab::Account => {
                        if !self.accts.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                for (i, a) in self.accts.iter().enumerate() {
                                    if chip(ui, &t, &a.cfg.email, self.form_idx == Some(i)).clicked() {
                                        pick = Some(Some(i));
                                    }
                                }
                                if chip(ui, &t, &format!("{}  Konto hinzufügen", ic::PLUS), self.form_idx.is_none()).clicked() {
                                    pick = Some(None);
                                }
                            });
                            ui.add_space(10.0);
                        }
                        let label = if self.form_idx.is_some() { "Speichern & verbinden" } else { "Konto hinzufügen" };
                        let (s, tst) = account_form(ui, &t, &mut self.form, label);
                        save_account = s;
                        test = tst;
                        if let Some(i) = self.form_idx {
                            ui.add_space(14.0);
                            ui.separator();
                            ui.horizontal(|ui| {
                                let txt = if self.confirm_remove { "Wirklich entfernen? Nochmal klicken" } else { "Konto entfernen" };
                                if ui.button(RichText::new(format!("{}  {txt}", ic::USER_MINUS)).color(t.danger)).clicked() {
                                    if self.confirm_remove {
                                        remove = Some(i);
                                    } else {
                                        self.confirm_remove = true;
                                    }
                                }
                                ui.label(RichText::new("Nur aus Rivet – die Mails auf dem Server bleiben erhalten.").size(12.0).color(t.weak));
                            });
                        }
                    }
                    SettingsTab::Rules => {
                        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| self.rules_tab(ui, &t));
                    }
                    SettingsTab::Signature => {
                        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| self.signature_tab(ui, &t));
                    }
                    SettingsTab::About => about(ui, &t),
                }
            });
        if prefs_changed {
            self.set_prefs();
        }
        if test {
            self.test_login();
        }
        if let Some(p) = pick {
            self.open_account_settings(p);
            tab = SettingsTab::Account;
        }
        if let Some(i) = remove {
            self.remove_account(i);
            tab = SettingsTab::Account;
        }
        if save_account {
            self.save_account();
            if self.form.result.is_none() && !self.status_err && !self.form.save_after {
                open = false;
            }
        }
        self.settings = if open { Some(tab) } else { None };
    }

    /// Servereinstellungen im Hintergrund suchen, falls im Formular angefordert
    fn discover(&mut self) {
        if !std::mem::take(&mut self.form.want_discover) {
            return;
        }
        let email = self.form.cfg.email.trim().to_string();
        if self.form.domain().is_none() {
            return;
        }
        self.form.discovering = Some(email.clone());
        self.form.discovered_for = email.clone();
        self.form.discover_msg = None;
        let sink = self.sink.clone();
        thread::spawn(move || {
            let r = crate::autoconfig::discover(&email).map_err(|e| format!("{e:#}"));
            sink.send(Ev::Autoconfig(email, r));
        });
    }

    // ---------- Regeln ----------

    /// Regeln auf Mails im Posteingang eines Kontos anwenden. Gibt die UIDs zurück,
    /// die den Posteingang verlassen (verschoben oder gelöscht).
    fn apply_rules(&mut self, acc: usize, items: &[Header], allow_reply: bool) -> HashSet<u32> {
        let mut gone = HashSet::new();
        if items.is_empty() || !self.rules.iter().any(|r| r.enabled) {
            return gone;
        }
        let email = self.accts[acc].cfg.email.clone();
        let own: Vec<String> = self.accts.iter().map(|a| a.cfg.email.clone()).collect();
        let now = chrono::Utc::now().timestamp();
        let (mut seen, mut flag, mut del) = (vec![], vec![], vec![]);
        let mut moves: std::collections::BTreeMap<String, Vec<u32>> = Default::default();
        let mut touched = 0;
        let mut replied = vec![];
        for h in items {
            let o = rules::evaluate(&self.rules, &email, h);
            if o == rules::Outcome::default() {
                continue;
            }
            touched += 1;
            if o.mark_read && !h.seen {
                seen.push(h.uid);
            }
            if o.flag && !h.flagged {
                flag.push(h.uid);
            }
            if allow_reply {
                for (ri, subject, text) in o.replies {
                    let Some(to) = rules::reply_target(h, &own) else { continue };
                    let key = self.rules[ri].name.clone();
                    if self.rule_state.may_reply(&key, &to, now) {
                        self.rule_state.note_reply(&key, &to, now);
                        self.send_auto(acc, h, &to, subject, text);
                        replied.push(to);
                    }
                }
            }
            if o.delete {
                del.push(h.uid);
                gone.insert(h.uid);
            } else if let Some(f) = o.move_to.filter(|f| !f.eq_ignore_ascii_case(INBOX)) {
                moves.entry(f).or_default().push(h.uid);
                gone.insert(h.uid);
            }
        }
        if touched == 0 {
            return gone;
        }
        let inbox = || INBOX.to_string();
        if !seen.is_empty() {
            self.cmd(acc, Cmd::Store(inbox(), seen, "+FLAGS.SILENT (\\Seen)".into()));
        }
        if !flag.is_empty() {
            self.cmd(acc, Cmd::Store(inbox(), flag, "+FLAGS.SILENT (\\Flagged)".into()));
        }
        for (f, uids) in moves {
            self.cmd(acc, Cmd::Move(inbox(), uids, f));
        }
        if !del.is_empty() {
            self.cmd(acc, Cmd::DeleteMany(inbox(), del));
        }
        if !gone.is_empty() && self.in_view(acc, INBOX) {
            self.headers.retain(|h| !(h.acc == acc && gone.contains(&h.uid)));
            if self.selected.is_some_and(|(a, u)| a == acc && gone.contains(&u)) {
                self.selected = None;
            }
            self.marked.retain(|&(a, u)| !(a == acc && gone.contains(&u)));
            self.view_dirty = true;
        }
        let mut msg = format!("{} Regeln: {touched} Nachricht{} bearbeitet", ic::FUNNEL, if touched == 1 { "" } else { "en" });
        if !replied.is_empty() {
            msg += &format!(" · automatische Antwort an {}", replied.join(", "));
        }
        self.info(msg);
        gone
    }

    /// Automatische Antwort einer Regel senden (im Hintergrund, mit Ablage in „Gesendet“)
    fn send_auto(&self, acc: usize, h: &Header, to: &str, subject: String, text: String) {
        let Some(a) = self.accts.get(acc) else { return };
        let cfg = a.cfg.clone();
        let pass = a.smtp_pass.clone();
        let cmd = a.backend.as_ref().map(|b| b.cmd.clone());
        let refs = format!("{} {}", h.references, h.message_id).trim().to_string();
        let draft = Draft {
            to: to.to_string(),
            subject,
            body: format!("{}{}", text.trim_end(), smtp::signature(&cfg)),
            in_reply_to: Some(h.message_id.clone()).filter(|m| !m.is_empty()),
            references: Some(refs).filter(|r| !r.is_empty()),
            auto_reply: true,
            ..Default::default()
        };
        let sink = self.sink.clone();
        let to = to.to_string();
        thread::spawn(move || {
            let res = smtp::build(&cfg, &draft).and_then(|m| smtp::send(&cfg, &pass, &m).map(|_| m.formatted()));
            match res {
                Ok(bytes) => {
                    if let Some(c) = cmd {
                        let _ = c.send(Cmd::AppendSent(bytes));
                    }
                }
                Err(e) => sink.send(Ev::Error(format!("Automatische Antwort an {to} fehlgeschlagen: {e:#}"))),
            }
        });
    }

    /// Regeln jetzt auf den ganzen Posteingang anwenden (ohne automatische Antworten)
    fn apply_rules_now(&mut self) {
        for i in 0..self.accts.len() {
            self.cmd(i, Cmd::Open(INBOX.into()));
        }
        self.rules_now = true;
    }

    fn save_rules(&mut self) {
        Self::sync_body_terms(&self.rules);
        if let Err(e) = rules::save(&self.rules) {
            self.error(format!("Regeln nicht gespeichert: {e:#}"));
        }
    }

    /// Suchbegriffe der „Mailtext“-Bedingungen an die Mailserver-Threads weitergeben
    fn sync_body_terms(r: &[Rule]) {
        if let Ok(mut t) = crate::backend::BODY_TERMS.write() {
            *t = rules::body_terms(r);
        }
    }

    /// Vorlage „Newsletter einsortieren“: Ordner „Newsletter“ suchen oder anlegen, Regel öffnen
    fn newsletter_rule(&mut self) {
        let acc = if self.unified { self.default_acc() } else { self.acc };
        let Some(a) = self.accts.get(acc) else { return };
        let existing = a.folders.iter().find(|f| f.leaf().eq_ignore_ascii_case("newsletter")).map(|f| f.name.clone());
        let target = match existing {
            Some(n) => n,
            None => {
                let n = self.new_folder_name(acc, None, "Newsletter");
                self.cmd(acc, Cmd::CreateFolder(n.clone()));
                n
            }
        };
        let mut r = rules::newsletter_rule(target);
        if self.multi() {
            r.account = self.accts[acc].cfg.email.clone();
        }
        self.rules.push(r);
        self.rule_edit = Some(self.rules.len() - 1);
        self.save_rules();
    }

    /// Neue Regel „Mails von …“ aus einer Nachricht anlegen und im Editor öffnen
    fn rule_from_mail(&mut self, mk: Mk) {
        let Some(h) = self.headers.iter().find(|h| (h.acc, h.uid) == mk) else { return };
        let mut r = Rule::new();
        r.name = format!("Mails von {}", if h.from.is_empty() { &h.from_email } else { &h.from });
        r.conds = vec![rules::Cond { field: rules::Field::From, op: rules::Op::Contains, value: h.from_email.clone() }];
        if self.multi() {
            r.account = self.accts.get(mk.0).map(|a| a.cfg.email.clone()).unwrap_or_default();
        }
        self.rules.push(r);
        self.rule_edit = Some(self.rules.len() - 1);
        self.save_rules();
        self.settings = Some(SettingsTab::Rules);
    }

    fn rules_tab(&mut self, ui: &mut Ui, t: &Theme) {
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if accent_button(ui, t, &format!("{}  Neue Regel", ic::PLUS)).clicked() {
                self.rules.push(Rule::new());
                self.rule_edit = Some(self.rules.len() - 1);
                changed = true;
            }
            if ui
                .add_enabled(!self.accts.is_empty(), egui::Button::new(format!("{}  Vorlage: Newsletter", ic::NEWSPAPER)))
                .on_hover_text("Mails mit „unsubscribe“ oder „abmelden“ im Text in den Ordner „Newsletter“ verschieben")
                .clicked()
            {
                self.newsletter_rule();
            }
            if ui
                .add_enabled(self.rules.iter().any(|r| r.enabled) && !self.accts.is_empty(), egui::Button::new(format!("{}  Jetzt auf Posteingang anwenden", ic::PLAY)))
                .on_hover_text("Sortiert, markiert und löscht nach den Regeln – ohne automatische Antworten")
                .clicked()
            {
                self.apply_rules_now();
            }
        });
        ui.label(
            RichText::new("Regeln wirken auf neu eingehende Mails im Posteingang – auch auf solche, die ankommen, während Rivet geschlossen ist. Von oben nach unten.")
                .size(12.0)
                .color(t.weak),
        );
        ui.add_space(8.0);
        if self.rules.is_empty() {
            ui.label(RichText::new("Noch keine Regeln. Tipp: Rechtsklick auf eine Mail → „Regel erstellen …“").color(t.weak));
        }
        let mut action: Option<(usize, &str)> = None;
        let n = self.rules.len();
        for i in 0..n {
            let open = self.rule_edit == Some(i);
            Frame::new()
                .fill(if open { t.accent_a(18) } else { t.text_a(6) })
                .stroke(Stroke::new(1.0, if open { t.accent_a(90) } else { t.border }))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let r = &mut self.rules[i];
                        if ui.checkbox(&mut r.enabled, "").on_hover_text("Regel aktiv").changed() {
                            changed = true;
                        }
                        let head = ui.add(
                            egui::Label::new(RichText::new(&r.name).family(bold()).color(if r.enabled { t.text } else { t.weak }))
                                .truncate()
                                .sense(Sense::click()),
                        );
                        if head.clicked() {
                            action = Some((i, "edit"));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button(ic::TRASH).on_hover_text("Löschen").clicked() {
                                action = Some((i, "del"));
                            }
                            if ui.add_enabled(i + 1 < n, egui::Button::new(ic::ARROW_DOWN).small()).on_hover_text("Nach unten").clicked() {
                                action = Some((i, "down"));
                            }
                            if ui.add_enabled(i > 0, egui::Button::new(ic::ARROW_UP).small()).on_hover_text("Nach oben").clicked() {
                                action = Some((i, "up"));
                            }
                            let pen = if open { ic::CARET_UP } else { ic::PENCIL_SIMPLE };
                            if ui.small_button(pen).on_hover_text(if open { "Zuklappen" } else { "Bearbeiten" }).clicked() {
                                action = Some((i, "edit"));
                            }
                            ui.add(egui::Label::new(RichText::new(r.summary()).size(12.0).color(t.weak)).truncate());
                        });
                    });
                    if open {
                        ui.add_space(6.0);
                        changed |= self.rule_editor(ui, t, i);
                    }
                });
            ui.add_space(4.0);
        }
        if let Some((i, a)) = action {
            match a {
                "edit" => self.rule_edit = if self.rule_edit == Some(i) { None } else { Some(i) },
                "del" => {
                    self.rules.remove(i);
                    self.rule_edit = None;
                    changed = true;
                }
                "up" => {
                    self.rules.swap(i, i - 1);
                    self.rule_edit = self.rule_edit.map(|e| if e == i { i - 1 } else if e == i - 1 { i } else { e });
                    changed = true;
                }
                "down" => {
                    self.rules.swap(i, i + 1);
                    self.rule_edit = self.rule_edit.map(|e| if e == i { i + 1 } else if e == i + 1 { i } else { e });
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            self.save_rules();
        }
    }

    /// Editor einer Regel; true = geändert
    fn rule_editor(&mut self, ui: &mut Ui, t: &Theme, i: usize) -> bool {
        let mut changed = false;
        let accounts: Vec<String> = self.accts.iter().map(|a| a.cfg.email.clone()).collect();
        // Ordner des gewählten Kontos (bei „alle Konten“: des ersten)
        let acc_idx = self.accts.iter().position(|a| a.cfg.email.eq_ignore_ascii_case(self.rules[i].account.trim())).unwrap_or(0);
        let all: Vec<&Folder> = self.accts.get(acc_idx).map(|a| a.folders.iter().filter(|f| f.role != Role::Inbox).collect()).unwrap_or_default();
        // Vorschlag beim Ankreuzen: Archiv, sonst ein eigener Ordner – nie Gesendet/Entwürfe
        let default_folder = all
            .iter()
            .find(|f| f.role == Role::Archive)
            .or_else(|| all.iter().find(|f| f.role == Role::Other))
            .or_else(|| all.first())
            .map(|f| f.name.clone());
        let folders: Vec<(String, String)> = all.iter().map(|f| (f.name.clone(), folder_label(f).1)).collect();
        let r = &mut self.rules[i];
        let id = ui.scope_id().with(("regel", i));
        egui::Grid::new(id.with("kopf")).num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Name");
            changed |= ui.add(egui::TextEdit::singleline(&mut r.name).desired_width(ui.available_width())).changed();
            ui.end_row();
            if accounts.len() > 1 || !r.account.is_empty() {
                ui.label("Konto");
                let shown = if r.account.is_empty() { "Alle Konten".to_string() } else { r.account.clone() };
                egui::ComboBox::from_id_salt(id.with("konto")).selected_text(shown).width(260.0).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut r.account, String::new(), "Alle Konten").changed();
                    for a in &accounts {
                        changed |= ui.selectable_value(&mut r.account, a.clone(), a).changed();
                    }
                });
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Wenn");
            egui::ComboBox::from_id_salt(id.with("alle")).selected_text(if r.match_all { "alle" } else { "eine" }).width(70.0).show_ui(ui, |ui| {
                changed |= ui.selectable_value(&mut r.match_all, true, "alle").changed();
                changed |= ui.selectable_value(&mut r.match_all, false, "eine").changed();
            });
            ui.label("der Bedingungen zutreffen:");
        });
        let mut remove = None;
        let nc = r.conds.len();
        for (ci, c) in r.conds.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                egui::ComboBox::from_id_salt(id.with(("feld", ci))).selected_text(c.field.label()).width(150.0).show_ui(ui, |ui| {
                    for f in rules::Field::ALL {
                        changed |= ui.selectable_value(&mut c.field, f, f.label()).changed();
                    }
                });
                // im Mailtext sucht der Server: nur „enthält“ / „enthält nicht“
                if c.field == rules::Field::Body && !matches!(c.op, rules::Op::Contains | rules::Op::NotContains) {
                    c.op = rules::Op::Contains;
                    changed = true;
                }
                let ops: &[rules::Op] = if c.field == rules::Field::Body { &[rules::Op::Contains, rules::Op::NotContains] } else { &rules::Op::ALL };
                egui::ComboBox::from_id_salt(id.with(("op", ci))).selected_text(c.op.label()).width(110.0).show_ui(ui, |ui| {
                    for &o in ops {
                        changed |= ui.selectable_value(&mut c.op, o, o.label()).changed();
                    }
                });
                // von rechts: erst der Knopf, dann füllt das Feld exakt den Rest (sonst wächst das Fenster)
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(nc > 1, egui::Button::new(ic::X).small()).on_hover_text("Bedingung entfernen").clicked() {
                        remove = Some(ci);
                    }
                    let hint = if c.field == rules::Field::Body { "z. B. unsubscribe" } else { "z. B. @firma.de" };
                    changed |= ui.add(egui::TextEdit::singleline(&mut c.value).hint_text(hint).desired_width(ui.available_width().max(80.0))).changed();
                });
            });
        }
        if let Some(ci) = remove {
            r.conds.remove(ci);
            changed = true;
        }
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            if ui.small_button(format!("{}  Bedingung", ic::PLUS)).clicked() {
                r.conds.push(rules::Cond::default());
                changed = true;
            }
        });
        ui.add_space(8.0);
        ui.label("Dann:");
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            let mut mv = !r.move_to.is_empty();
            if ui.checkbox(&mut mv, "Verschieben nach").changed() {
                r.move_to = if mv { default_folder.clone().unwrap_or_else(|| "Archiv".into()) } else { String::new() };
                changed = true;
            }
            if mv {
                let shown = folders.iter().find(|f| f.0 == r.move_to).map(|f| f.1.clone()).unwrap_or_else(|| mime::decode_utf7(&r.move_to));
                egui::ComboBox::from_id_salt(id.with("ordner")).selected_text(shown).width(200.0).show_ui(ui, |ui| {
                    for (name, label) in &folders {
                        changed |= ui.selectable_value(&mut r.move_to, name.clone(), label).changed();
                    }
                });
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add_space(14.0);
            changed |= ui.checkbox(&mut r.mark_read, "Als gelesen markieren").changed();
            changed |= ui.checkbox(&mut r.flag, "Mit Stern markieren").changed();
            let col = if r.delete { t.danger } else { t.text };
            changed |= ui.checkbox(&mut r.delete, RichText::new("In den Papierkorb").color(col)).changed();
        });
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            if ui.checkbox(&mut r.auto_reply, "Automatisch antworten").changed() {
                if r.auto_reply && r.reply.trim().is_empty() {
                    r.reply = "Vielen Dank für Ihre Nachricht.\n\nIch bin derzeit nicht erreichbar und melde mich so bald wie möglich.".into();
                }
                changed = true;
            }
        });
        if r.auto_reply {
            ui.indent(id.with("antwort"), |ui| {
                ui.horizontal(|ui| {
                    ui.label("Betreff");
                    changed |= ui.add(egui::TextEdit::singleline(&mut r.reply_subject).hint_text("Re: <Betreff der Mail>").desired_width(ui.available_width())).changed();
                });
                changed |= ui.add(egui::TextEdit::multiline(&mut r.reply).desired_rows(4).desired_width(ui.available_width())).changed();
                ui.label(
                    RichText::new(format!(
                        "Mit Signatur des Kontos. Je Absender höchstens alle {} Tage; nie an Newsletter, Mailinglisten, automatische Absender, noreply-Adressen oder dich selbst.",
                        rules::REPLY_INTERVAL_SECS / 86400
                    ))
                    .size(11.5)
                    .color(t.weak),
                );
            });
        }
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            changed |= ui.checkbox(&mut r.stop, "Danach keine weiteren Regeln anwenden").changed();
        });
        if !r.has_action() {
            ui.label(RichText::new(format!("{} Diese Regel tut noch nichts – bitte eine Aktion wählen.", ic::INFO)).size(12.0).color(t.weak));
        } else if r.conds.iter().all(|c| c.value.trim().is_empty()) {
            ui.label(RichText::new(format!("{} Bitte eine Bedingung ausfüllen – Regeln ohne Bedingung greifen nie.", ic::INFO)).size(12.0).color(t.weak));
        }
        changed
    }

    fn signature_tab(&mut self, ui: &mut Ui, t: &Theme) {
        if self.accts.is_empty() {
            ui.label(RichText::new("Erst ein Konto einrichten.").color(t.weak));
            return;
        }
        if self.sig_edit.len() != self.accts.len() {
            self.sig_edit = self.accts.iter().map(|a| a.cfg.signature.clone().unwrap_or_default()).collect();
        }
        ui.label(
            RichText::new("Wird unter jede neue Nachricht, Antwort und Weiterleitung gesetzt (mit dem üblichen Trenner „-- “). Beim Wechsel des Absenders tauscht Rivet sie mit.")
                .size(12.0)
                .color(t.weak),
        );
        ui.add_space(8.0);
        let mut save = false;
        for (i, a) in self.accts.iter().enumerate() {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::new(4.0, 14.0), Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(2), avatar_color(&a.cfg.email));
                ui.label(RichText::new(format!("{} <{}>", a.name(), a.cfg.email)).family(bold()));
            });
            ui.add(
                egui::TextEdit::multiline(&mut self.sig_edit[i])
                    .hint_text("z. B.\nMax Mustermann\nBeispiel GmbH · Tel. 0123 456789")
                    .desired_rows(4)
                    .desired_width(ui.available_width())
                    .font(egui::TextStyle::Monospace),
            );
            ui.add_space(10.0);
        }
        let dirty = self.accts.iter().zip(&self.sig_edit).any(|(a, s)| a.cfg.signature.as_deref().unwrap_or("") != s.as_str());
        ui.horizontal(|ui| {
            if ui.add_enabled(dirty, egui::Button::new(RichText::new(format!("{}  Signaturen speichern", ic::FLOPPY_DISK)))).clicked() {
                save = true;
            }
            if dirty && ui.button("Verwerfen").clicked() {
                self.sig_edit.clear();
            }
        });
        if save {
            let mut list: Vec<Config> = self.accts.iter().map(|a| (*a.cfg).clone()).collect();
            for (c, s) in list.iter_mut().zip(&self.sig_edit) {
                c.signature = Some(s.trim_end().to_string()).filter(|s| !s.trim().is_empty());
            }
            match config::save_all(&list) {
                Ok(()) => {
                    // nur die Signatur ändert sich: Verbindungen bleiben bestehen
                    for (a, c) in self.accts.iter_mut().zip(list) {
                        a.cfg = Arc::new(c);
                    }
                    self.sig_edit.clear();
                    self.info(format!("{} Signaturen gespeichert", ic::CHECK_CIRCLE));
                }
                Err(e) => self.error(format!("Speichern fehlgeschlagen: {e:#}")),
            }
        }
    }

    fn test_login(&mut self) {
        match self.form.to_config() {
            Ok(c) => {
                self.form.testing = true;
                self.form.result = None;
                let sink = self.sink.clone();
                thread::spawn(move || {
                    let r = c
                        .imap
                        .secret()
                        .and_then(|p| p.ok_or_else(|| anyhow::anyhow!("Kein Passwort")))
                        .and_then(|p| backend::test_login(&c, &p));
                    sink.send(Ev::LoginTest(r.err().map(|e| format!("{e:#}"))));
                });
            }
            Err(e) => self.form.result = Some(Err(e)),
        }
    }

    fn save_account(&mut self) {
        if self.form.discovering.is_some() || (self.form.cfg.imap.host.trim().is_empty() && self.form.domain().is_some()) {
            // erst Server ermitteln, dann automatisch speichern
            self.form.save_after = true;
            if self.form.discovering.is_none() {
                self.form.want_discover = true;
                self.discover();
            }
            return;
        }
        let c = match self.form.to_config() {
            Ok(c) => c,
            Err(e) => {
                self.form.result = Some(Err(e));
                return;
            }
        };
        let mut list: Vec<Config> = self.accts.iter().map(|a| (*a.cfg).clone()).collect();
        let idx = match self.form_idx {
            Some(i) if i < list.len() => {
                list[i] = c.clone();
                i
            }
            _ => {
                list.push(c.clone());
                list.len() - 1
            }
        };
        if let Err(e) = config::save_all(&list) {
            self.form.result = Some(Err(format!("Speichern fehlgeschlagen: {e:#}")));
            return;
        }
        self.form.result = None;
        let a = self.make_acct(c);
        if idx < self.accts.len() {
            self.accts[idx] = a; // alte Verbindung wird beendet
        } else {
            self.accts.push(a);
        }
        self.form_idx = Some(idx);
        self.connect(idx);
        if self.multi() {
            self.unified = false;
            self.open_unified();
        } else {
            self.reset_view(0, false, INBOX.into());
        }
    }

    /// Konto aus Rivet entfernen (Mails auf dem Server bleiben unberührt)
    fn remove_account(&mut self, i: usize) {
        let mut list: Vec<Config> = self.accts.iter().map(|a| (*a.cfg).clone()).collect();
        if i >= list.len() {
            return;
        }
        let gone = list.remove(i);
        crate::backend::drop_disk_cache(&gone);
        if let Err(e) = config::save_all(&list) {
            self.form.result = Some(Err(format!("Speichern fehlgeschlagen: {e:#}")));
            return;
        }
        self.composers.retain(|c| c.acc != i);
        for c in &mut self.composers {
            if c.acc > i {
                c.acc -= 1;
            }
        }
        self.start_all(list);
        self.open_account_settings(if self.accts.is_empty() { None } else { Some(0) });
        self.info(format!("{} Konto {} entfernt", ic::CHECK_CIRCLE, gone.email));
    }
    fn welcome(&mut self, ui: &mut Ui) {
        let t = self.theme;
        let mut save = false;
        let mut test = false;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(36.0);
                logo(ui, 84.0, &t);
                ui.add_space(10.0);
                wordmark(ui, 40.0, &t);
                ui.label(RichText::new("Schnell, stabil, mit Push und Anhängen.").color(t.weak));
                ui.add_space(22.0);
            });
            ui.vertical_centered(|ui| {
                Frame::new()
                    .fill(t.surface)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(24))
                    .show(ui, |ui| {
                        ui.set_width(520.0f32.min(ui.available_width()));
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            ui.label(RichText::new("Konto einrichten").size(18.0).family(bold()));
                            ui.add_space(8.0);
                            let (s, tst) = account_form(ui, &t, &mut self.form, "Los geht's");
                            save = s;
                            test = tst;
                        });
                    });
            });
        });
        if test {
            self.test_login();
        }
        if save {
            self.save_account();
        }
    }

    fn confirm_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(mks) = self.confirm_delete.clone() else { return };
        let t = self.theme;
        let subject = match mks.as_slice() {
            [mk] => self.headers.iter().find(|h| (h.acc, h.uid) == *mk).map(|h| h.subject.clone()).unwrap_or_default(),
            _ => format!("{} Nachrichten", mks.len()),
        };
        let title = if mks.len() == 1 { "Nachricht löschen?".to_string() } else { format!("{} Nachrichten löschen?", mks.len()) };
        let hint = if mks.len() == 1 { "Sie wird in den Papierkorb verschoben." } else { "Sie werden in den Papierkorb verschoben." };
        let mut result = None;
        let modal = egui::Modal::new(Id::unique("confirm-delete")).show(ctx, |ui| {
            ui.set_width(dlg_width(ui));
            ui.label(RichText::new(format!("{}  {title}", ic::TRASH)).size(17.0).family(bold()));
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(subject).color(t.weak)).truncate());
            ui.label(RichText::new(hint).size(12.5).color(t.weak));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if accent_button(ui, &t, "Löschen").clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    result = Some(true);
                }
                if ui.button("Abbrechen").clicked() {
                    result = Some(false);
                }
            });
        });
        if modal.should_close() && result.is_none() {
            result = Some(false);
        }
        match result {
            Some(true) => {
                self.confirm_delete = None;
                self.delete(&mks);
            }
            Some(false) => self.confirm_delete = None,
            None => {}
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let n = self.total_unread();
        let title = if n > 0 { format!("Rivet – {n} ungelesen") } else { "Rivet".into() };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

impl eframe::App for RivetApp {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        self.discover();
        self.images.poll();
        self.web.poll();
        // echte HTML-Ansicht früh starten, damit die erste Mail sofort erscheint
        if let Some(x) = x11_window(frame) {
            self.live.start(x);
        }
        for l in self.live.poll() {
            self.open_link(&l);
        }
        for (name, data) in self.live.take_saves() {
            self.save_file("Bild speichern", name, data);
        }
        if ctx.input(|i| i.pointer.is_moving()) {
            self.live.hover = None; // Zeiger ist außerhalb der Mail
        }
        self.shortcuts(&ctx);
        self.live_used = false;
        let t = self.theme;

        egui::Panel::top("header")
            .frame(Frame::new().fill(t.side).inner_margin(Margin::symmetric(14, 8)))
            .show_separator_line(true)
            .show(ui, |ui| self.header(ui));
        egui::Panel::bottom("status")
            .frame(Frame::new().fill(t.side).inner_margin(Margin::symmetric(14, 4)))
            .exact_size(26.0)
            .show(ui, |ui| self.statusbar(ui));

        if self.accts.is_empty() {
            egui::CentralPanel::default().frame(Frame::new().fill(t.bg)).show(ui, |ui| self.welcome(ui));
        } else {
            egui::Panel::left("folders")
                .frame(Frame::new().fill(t.side).inner_margin(Margin::symmetric(10, 8)))
                .resizable(true)
                .default_size(232.0)
                .size_range(170.0..=380.0)
                .show(ui, |ui| self.sidebar(ui));
            if self.prefs.preview_pane {
                egui::Panel::left("list")
                    .frame(Frame::new().fill(t.surface))
                    .resizable(true)
                    .default_size(430.0)
                    .size_range(300.0..=760.0)
                    .show(ui, |ui| self.list(ui));
                egui::CentralPanel::default().frame(Frame::new().fill(t.bg)).show(ui, |ui| self.reader(ui));
            } else {
                egui::CentralPanel::default().frame(Frame::new().fill(t.surface)).show(ui, |ui| {
                    if self.selected.is_some() {
                        Frame::new().inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
                            if ui.button(format!("{}  Zurück zur Liste", ic::ARROW_LEFT)).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                                self.selected = None;
                            }
                        });
                        Frame::new().fill(t.bg).show(ui, |ui| self.reader(ui));
                    } else {
                        self.list(ui);
                    }
                });
            }
        }

        self.composer_windows(&ctx);
        self.settings_window(&ctx);
        self.source_window(&ctx);
        self.confirm_delete_dialog(&ctx);
        self.folder_dialog(&ctx);
        self.drops(&ctx);
        self.drag_preview(&ctx);
        self.update_title(&ctx);
        resize_edges(&ctx, &t);
        self.live.end_frame(&ctx);

        // regelmäßig wecken, damit Spinner laufen und Zeitangaben aktuell bleiben
        if self.any_conn(Conn::Connecting) || self.loading.is_some() || self.composers.iter().any(|c| c.sending) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        self.theme.bg.to_normalized_gamma_f32()
    }
}

// ---------- Bausteine ----------

/// X11-Fenster von Rivet (für die eingebettete HTML-Ansicht)
fn x11_window(frame: &eframe::Frame) -> Option<u64> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match frame.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => Some(h.window as u64),
        RawWindowHandle::Xcb(h) => Some(h.window.get() as u64),
        _ => None,
    }
}

fn smtp_sig_only(body: &str) -> &str {
    // Ein Entwurf, der nur aus der Signatur besteht, gilt als leer
    match body.find("-- \n") {
        Some(0) => body.trim(),
        Some(i) if body[..i].trim().is_empty() => body.trim(),
        _ => "\u{0}",
    }
}

fn desktop_notify(summary: String, body: String) {
    thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .appname("Rivet")
            .summary(&summary)
            .body(&body)
            .icon("rivet")
            .timeout(notify_rust::Timeout::Milliseconds(7000))
            .show();
    });
}

fn unique_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (1..1000).map(|i| dir.join(format!("{stem} ({i}){ext}"))).find(|p| !p.exists()).unwrap_or(p)
}

fn bold() -> egui::FontFamily {
    egui::FontFamily::Name("bold".into())
}

fn setup_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontFamily};
    let mut fonts = egui::FontDefinitions::default();
    // Markenschriften (SIL OFL, siehe assets/fonts): Inter für die Oberfläche, Space Grotesk für die Wortmarke
    fonts.font_data.insert("inter".into(), Arc::new(FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf"))));
    fonts.font_data.insert("inter-semibold".into(), Arc::new(FontData::from_static(include_bytes!("../assets/fonts/Inter-SemiBold.ttf"))));
    fonts.font_data.insert("space-grotesk".into(), Arc::new(FontData::from_static(include_bytes!("../assets/fonts/SpaceGrotesk-Bold.ttf"))));
    if let Some(v) = fonts.families.get_mut(&FontFamily::Proportional) {
        v.insert(0, "inter".into());
    }
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // Ersatzschriften für Pfeile, Symbole und Emoji (einfarbig), falls vorhanden
    for (key, family) in [("dejavu", "DejaVu Sans"), ("symbola", "Symbola")] {
        let Ok(out) = std::process::Command::new("fc-match").args(["-f", "%{file}", family]).output() else { continue };
        let path = String::from_utf8_lossy(&out.stdout).to_string();
        let file = path.rsplit('/').next().unwrap_or("").to_lowercase();
        if !file.contains(&key[..4]) || file.contains("color") {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            fonts.font_data.insert(key.into(), Arc::new(FontData::from_owned(bytes)));
            for fam in [FontFamily::Proportional, FontFamily::Monospace] {
                if let Some(v) = fonts.families.get_mut(&fam) {
                    v.push(key.into());
                }
            }
        }
    }
    // Reihenfolge: Hauptschrift, dann Phosphor-Icons, dann Ersatzschriften.
    // (Aus den eingebetteten Inter-Dateien sind die Private-Use-Zeichen entfernt, siehe
    // assets/fonts/README.md – sonst würden sie die Icons überdecken.)
    let rest: Vec<String> = fonts.families[&FontFamily::Proportional]
        .iter()
        .filter(|n| n.as_str() != "inter" && n.as_str() != "phosphor")
        .cloned()
        .collect();
    let family = |first: &str| {
        [first.to_string(), "phosphor".to_string()].into_iter().chain(rest.iter().cloned()).collect::<Vec<_>>()
    };
    fonts.families.insert(FontFamily::Proportional, family("inter"));
    fonts.families.insert(bold(), family("inter-semibold"));
    fonts.families.insert(FontFamily::Name("wordmark".into()), family("space-grotesk"));
    ctx.set_fonts(fonts);
}

/// Das App-Icon als Vektorgrafik (gleiche Geometrie wie assets/rivet-icon.svg, Raster 120).
fn logo(ui: &mut Ui, size: f32, t: &Theme) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let s = size / 120.0;
    let at = |x: f32, y: f32| Pos2::new(rect.left() + x * s, rect.top() + y * s);
    let rust = Color32::from_rgb(0xB7, 0x41, 0x0E);
    let cream = Color32::from_rgb(0xFF, 0xF4, 0xE8);
    let bg = if t.dark && t.name == "Rivet" { Color32::from_rgb(0x29, 0x25, 0x24) } else { rust };
    let core = if t.dark && t.name == "Rivet" { Color32::from_rgb(0xF9, 0x73, 0x16) } else { cream };
    p.rect_filled(rect, 28.0 * s, bg);
    let w = (if size < 40.0 { 9.0 } else { 6.0 }) * s;
    let env = Rect::from_min_max(at(22.0, 34.0), at(98.0, 88.0));
    p.rect_stroke(env, 7.0 * s, Stroke::new(w, cream), egui::StrokeKind::Middle);
    let stroke = Stroke::new(w, cream);
    p.line_segment([at(25.0, 39.0), at(60.0, 66.0)], stroke);
    p.line_segment([at(60.0, 66.0), at(95.0, 39.0)], stroke);
    p.circle_filled(at(60.0, 66.0), 7.5 * s, core);
    if size >= 60.0 {
        p.circle_filled(at(60.0, 66.0), 2.8 * s, bg);
    }
}

fn logo_mono(ui: &mut Ui, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let s = size / 120.0;
    let at = |x: f32, y: f32| Pos2::new(rect.left() + x * s, rect.top() + y * s);
    let st = Stroke::new(7.0 * s, color);
    p.rect_stroke(Rect::from_min_max(at(16.0, 28.0), at(104.0, 92.0)), 8.0 * s, st, egui::StrokeKind::Middle);
    p.line_segment([at(20.0, 34.0), at(60.0, 64.0)], st);
    p.line_segment([at(60.0, 64.0), at(100.0, 34.0)], st);
    p.circle_filled(at(60.0, 64.0), 8.0 * s, color);
}

/// Wortmarke "rivet" in Space Grotesk Bold – der i-Punkt ist eine Niete.
fn wordmark(ui: &mut Ui, size: f32, t: &Theme) {
    let font = FontId::new(size, egui::FontFamily::Name("wordmark".into()));
    let ink = t.text;
    let p = ui.painter();
    let g1 = p.layout_no_wrap("r".into(), font.clone(), ink);
    let g2 = p.layout_no_wrap("ı".into(), font.clone(), ink);
    let g3 = p.layout_no_wrap("vet".into(), font, ink);
    let tight = -size * 0.03; // letter-spacing -0.03em wie im Brand-Board
    let w = g1.size().x + g2.size().x + g3.size().x + 2.0 * tight;
    let h = g1.size().y;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter();
    let x2 = rect.left() + g1.size().x + tight;
    let x3 = x2 + g2.size().x + tight;
    let stem_center = x2 + g2.size().x / 2.0;
    p.galley(Pos2::new(rect.left(), rect.top()), g1, ink);
    p.galley(Pos2::new(x2, rect.top()), g2, ink);
    p.galley(Pos2::new(x3, rect.top()), g3, ink);
    let dot = if t.dark { Color32::from_rgb(0xF9, 0x73, 0x16) } else { Color32::from_rgb(0xB7, 0x41, 0x0E) };
    p.circle_filled(Pos2::new(stem_center, rect.top() + h * 0.24), size * 0.12, dot);
}

fn accent_button(ui: &mut Ui, t: &Theme, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(t.on_accent).family(bold()))
            .fill(t.accent)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(0.0, 30.0)),
    )
}

fn tool(ui: &mut Ui, icon: &str, tip: &str, enabled: bool) -> bool {
    ui.add_enabled(enabled, egui::Button::new(RichText::new(icon).size(18.0)).frame(false).min_size(Vec2::splat(30.0)))
        .on_hover_text(tip)
        .clicked()
}

/// Minimieren, Maximieren/Wiederherstellen, Schließen (von rechts nach links angelegt)
fn window_controls(ui: &mut Ui, t: &Theme) {
    let ctx = ui.ctx().clone();
    let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    let btn = |ui: &mut Ui, icon: &str, tip: &str, danger: bool| -> bool {
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(34.0, 30.0), Sense::click());
        let hovered = resp.hovered();
        if hovered {
            let fill = if danger { t.danger } else { t.text_a(28) };
            ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
        }
        let color = if hovered && danger { Color32::WHITE } else { t.weak };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, egui::FontId::proportional(16.0), color);
        resp.on_hover_text(tip).clicked()
    };
    ui.spacing_mut().item_spacing.x = 2.0;
    if btn(ui, ic::X, "Schließen", true) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    let (icon, tip) = if max { (ic::CORNERS_IN, "Wiederherstellen") } else { (ic::CORNERS_OUT, "Maximieren") };
    if btn(ui, icon, tip, false) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
    }
    if btn(ui, ic::MINUS, "Minimieren", false) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

/// Ohne Fensterrahmen des Systems: an den Rändern ziehen ändert die Größe.
fn resize_edges(ctx: &egui::Context, t: &Theme) {
    let (max, full) = ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.viewport().fullscreen.unwrap_or(false)));
    let rect = ctx.content_rect();
    if !max && !full {
        // feine Kontur, damit sich das Fenster vom Hintergrund abhebt
        ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::NULL.with("fensterrand")))
            .rect_stroke(rect.shrink(0.5), CornerRadius::ZERO, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    }
    if max || full {
        return;
    }
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 14.0;
    let (l, r) = (pos.x - rect.left() < EDGE, rect.right() - pos.x < EDGE);
    let (top, bottom) = (pos.y - rect.top() < EDGE, rect.bottom() - pos.y < EDGE);
    let (lc, rc) = (pos.x - rect.left() < CORNER, rect.right() - pos.x < CORNER);
    let (tc, bc) = (pos.y - rect.top() < CORNER, rect.bottom() - pos.y < CORNER);
    use egui::{CursorIcon as C, ResizeDirection as D};
    let dir = if (top && lc) || (l && tc) {
        Some((D::NorthWest, C::ResizeNwSe))
    } else if (top && rc) || (r && tc) {
        Some((D::NorthEast, C::ResizeNeSw))
    } else if (bottom && lc) || (l && bc) {
        Some((D::SouthWest, C::ResizeNeSw))
    } else if (bottom && rc) || (r && bc) {
        Some((D::SouthEast, C::ResizeNwSe))
    } else if l {
        Some((D::West, C::ResizeHorizontal))
    } else if r {
        Some((D::East, C::ResizeHorizontal))
    } else if top {
        Some((D::North, C::ResizeVertical))
    } else if bottom {
        Some((D::South, C::ResizeVertical))
    } else {
        None
    };
    if let Some((d, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(d));
        }
    }
}

fn separator_v(ui: &mut Ui, t: &Theme) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(9.0, 22.0), Sense::hover());
    ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0, t.border));
}

fn chip(ui: &mut Ui, t: &Theme, label: &str, on: bool) -> egui::Response {
    let (fill, color, stroke) = if on { (t.accent_a(40), t.accent, t.accent_a(120)) } else { (Color32::TRANSPARENT, t.weak, t.border) };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).color(color))
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke))
            .corner_radius(CornerRadius::same(20))
            .min_size(Vec2::new(0.0, 24.0)),
    )
}

fn nav_item(ui: &mut Ui, t: &Theme, icon: &str, label: &str, selected: bool, badge: usize, indent: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::click());
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 8.0, t.accent_a(if t.dark { 38 } else { 30 }));
    } else if resp.hovered() {
        p.rect_filled(rect, 8.0, t.text_a(14));
    }
    let color = if selected { t.accent } else { t.text };
    let x = rect.left() + 10.0 + indent;
    p.text(Pos2::new(x, rect.center().y), Align2::LEFT_CENTER, icon, FontId::proportional(17.0), if selected { t.accent } else { t.weak });
    let badge_w = if badge > 0 { 34.0 } else { 0.0 };
    let g = one_line(ui, label, FontId::proportional(14.0), color, rect.right() - x - 30.0 - badge_w);
    ui.painter().galley(Pos2::new(x + 28.0, rect.center().y - g.size().y / 2.0), g, color);
    if badge > 0 {
        let txt = if badge > 999 { "999+".to_string() } else { badge.to_string() };
        let g = ui.painter().layout_no_wrap(txt, FontId::proportional(11.5), t.on_accent);
        let br = Rect::from_center_size(Pos2::new(rect.right() - 8.0 - (g.size().x + 12.0) / 2.0, rect.center().y), Vec2::new(g.size().x + 12.0, 18.0));
        ui.painter().rect_filled(br, 9.0, t.accent);
        ui.painter().galley(br.center() - g.size() / 2.0, g, t.on_accent);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Gemeinsame Größe aller Fenster in der App (Verfassen, Quelltext, Einstellungen)
const WIN_SIZE: Vec2 = Vec2::new(720.0, 560.0);
const WIN_MIN: Vec2 = Vec2::new(440.0, 320.0);
/// Mindestabstand eines Fensters zum Rand des Hauptfensters
const WIN_GAP: f32 = 24.0;
/// Breite kleiner Dialoge (Rückfragen, Ordnername)
const DLG_W: f32 = 400.0;

/// Fenster mit einheitlicher Ausgangsgröße, mittig, verschiebbar und größenveränderbar. Passt das
/// Hauptfenster nicht, wird es kleiner angelegt und bleibt immer `WIN_GAP` vom Rand entfernt.
fn app_window<'a>(ctx: &egui::Context, title: impl Into<egui::WidgetText>, id: Id, cascade: f32) -> egui::Window<'a> {
    let area = ctx.content_rect().shrink(WIN_GAP);
    let size = WIN_SIZE.min(area.size());
    egui::Window::new(title)
        .id(id)
        .default_size(size)
        .min_size(WIN_MIN.min(area.size()))
        .max_size(area.size())
        .pivot(Align2::CENTER_CENTER)
        .default_pos(area.center() + Vec2::splat(cascade))
        .constrain_to(area)
        .collapsible(false)
        .resizable(true)
}

/// Breite kleiner Dialoge: fest, aber nie breiter als das Fenster abzüglich Rand
fn dlg_width(ui: &Ui) -> f32 {
    DLG_W.min(ui.ctx().content_rect().width() - 2.0 * WIN_GAP - 40.0).max(200.0)
}

fn count_label(n: usize) -> String {
    if n == 1 { "Nachricht".into() } else { format!("{n} Nachrichten") }
}

fn folder_label(f: &Folder) -> (&'static str, String) {
    match f.role {
        Role::Inbox => (ic::TRAY, "Posteingang".into()),
        Role::Sent => (ic::PAPER_PLANE_TILT, "Gesendet".into()),
        Role::Drafts => (ic::NOTE_PENCIL, "Entwürfe".into()),
        Role::Trash => (ic::TRASH, "Papierkorb".into()),
        Role::Junk => (ic::WARNING_OCTAGON, "Spam".into()),
        Role::Archive => (ic::ARCHIVE, "Archiv".into()),
        // Unterordner nur mit eigenem Namen (stehen eingerückt unter dem Oberordner), sonst voller Name
        Role::Other => (ic::FOLDER_SIMPLE, if f.depth > 0 { f.leaf() } else { &f.display }.to_string()),
    }
}

fn one_line(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width.max(10.0));
    ui.painter().layout_job(job)
}

/// Farbe für Kontokennzeichnungen (je Adresse, damit zwei Konten derselben Domain unterscheidbar bleiben)
fn avatar_color(seed: &str) -> Color32 {
    hue_color(seed)
}

/// Farbe des Absendersymbols: aus der Domain des Absenders errechnet, sodass alle Mails
/// einer Firma dieselbe Farbe haben (mail.github.com und github.com ebenfalls).
fn sender_color(name: &str, email: &str) -> Color32 {
    match email.trim().rsplit_once('@') {
        Some((_, d)) if !d.trim().is_empty() => hue_color(&base_domain(&d.trim().trim_end_matches('.').to_lowercase())),
        _ => hue_color(&name.to_lowercase()),
    }
}

/// news.shop.example.co.uk → example.co.uk, mail.github.com → github.com
fn base_domain(d: &str) -> String {
    let l: Vec<&str> = d.split('.').filter(|x| !x.is_empty()).collect();
    let n = l.len();
    if n <= 2 {
        return l.join(".");
    }
    let second_level = l[n - 1].len() == 2 && matches!(l[n - 2], "co" | "com" | "net" | "org" | "ac" | "gov" | "or" | "ne" | "edu");
    let take = if second_level { 3 } else { 2 };
    l[n - take..].join(".")
}

/// Stufenloser Farbton aus einem Text, bei fester wahrgenommener Helligkeit (OKLCH):
/// nie zu hell, nie zu dunkel, weiße Schrift bleibt überall gut lesbar.
fn hue_color(seed: &str) -> Color32 {
    // FNV-1a
    let h = seed.bytes().fold(0x811c9dc5u32, |a, b| (a ^ b as u32).wrapping_mul(0x01000193));
    let hue = (h % 3600) as f32 / 10.0;
    oklch(0.54, 0.135, hue)
}

/// OKLCH → sRGB; die Sättigung wird verringert, bis die Farbe darstellbar ist (Helligkeit bleibt).
fn oklch(l: f32, c: f32, hue_deg: f32) -> Color32 {
    let (sin, cos) = hue_deg.to_radians().sin_cos();
    let mut c = c;
    loop {
        let (a, b) = (c * cos, c * sin);
        let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
        let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
        let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
        let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
        let r = 4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3;
        let g = -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3;
        let bl = -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3;
        let inside = [r, g, bl].iter().all(|v| (-0.001..=1.001).contains(v));
        if inside || c <= 0.0 {
            let enc = |v: f32| {
                let v = v.clamp(0.0, 1.0);
                let v = if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                (v * 255.0).round() as u8
            };
            return Color32::from_rgb(enc(r), enc(g), enc(bl));
        }
        c -= 0.01;
    }
}

fn initials(name: &str) -> String {
    let parts: Vec<&str> = name.split(|c: char| c.is_whitespace() || c == '.' || c == '@' || c == '_').filter(|p| !p.is_empty()).collect();
    let mut s: String = parts.iter().take(2).filter_map(|p| p.chars().next()).collect();
    if s.is_empty() {
        s = "?".into();
    }
    s.to_uppercase()
}

fn avatar(ui: &mut Ui, name: &str, email: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    paint_avatar(ui.painter(), rect.center(), size, name, email);
}

fn paint_avatar(p: &egui::Painter, c: Pos2, size: f32, name: &str, email: &str) {
    p.circle_filled(c, size / 2.0, sender_color(name, email));
    p.text(c, Align2::CENTER_CENTER, initials(name), FontId::proportional(size * 0.4), Color32::WHITE);
}

fn message_row(ui: &mut Ui, t: &Theme, h: &Header, selected: bool, compact: bool, rh: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), rh), Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let p = ui.painter();
    let inner = rect.shrink2(Vec2::new(6.0, 2.0));
    if selected {
        p.rect_filled(inner, 8.0, t.accent_a(if t.dark { 42 } else { 32 }));
    } else if resp.hovered() {
        p.rect_filled(inner, 8.0, t.text_a(12));
    }
    let unread = !h.seen;
    let strong = if unread { t.text } else { t.text_a(215) };
    let weak = t.weak;
    let date_g = ui.painter().layout_no_wrap(h.date.clone(), FontId::proportional(12.0), if unread { t.accent } else { weak });
    let right = inner.right() - 10.0;
    let p = ui.painter();
    if unread {
        p.circle_filled(Pos2::new(inner.left() + 9.0, inner.center().y - if compact { 0.0 } else { 9.0 }), 3.5, t.accent);
    }
    let from = if h.from.is_empty() { "(unbekannt)" } else { &h.from };
    let subject = if h.subject.is_empty() { "(kein Betreff)" } else { &h.subject };
    let from_font = FontId::proportional(14.0);
    if compact {
        let x0 = inner.left() + 20.0;
        let from_w = (inner.width() * 0.28).clamp(90.0, 220.0);
        let g = one_line(ui, from, if unread { FontId::new(14.0, bold()) } else { from_font }, strong, from_w - 8.0);
        let y = inner.center().y - g.size().y / 2.0;
        ui.painter().galley(Pos2::new(x0, y), g, strong);
        let mut sx = x0 + from_w;
        let icons_w = if h.attachment { 22.0 } else { 0.0 } + if h.flagged { 20.0 } else { 0.0 };
        let sw = right - date_g.size().x - 14.0 - sx - icons_w;
        let g = one_line(ui, subject, FontId::proportional(13.5), if unread { t.text } else { weak }, sw);
        ui.painter().galley(Pos2::new(sx, inner.center().y - g.size().y / 2.0), g, weak);
        sx = right - date_g.size().x - 8.0 - icons_w;
        if h.flagged {
            ui.painter().text(Pos2::new(sx, inner.center().y), Align2::LEFT_CENTER, ic::STAR, FontId::proportional(14.0), t.accent);
            sx += 20.0;
        }
        if h.attachment {
            ui.painter().text(Pos2::new(sx, inner.center().y), Align2::LEFT_CENTER, ic::PAPERCLIP, FontId::proportional(14.0), weak);
        }
        ui.painter().galley(Pos2::new(right - date_g.size().x, inner.center().y - date_g.size().y / 2.0), date_g, weak);
    } else {
        let av = 34.0;
        let ax = inner.left() + 20.0 + av / 2.0;
        paint_avatar(ui.painter(), Pos2::new(ax, inner.center().y), av, from, &h.from_email);
        let x0 = ax + av / 2.0 + 12.0;
        let top = inner.top() + 11.0;
        let font = if unread { FontId::new(14.0, bold()) } else { from_font };
        let g = one_line(ui, from, font, strong, right - date_g.size().x - 12.0 - x0);
        let fh = g.size().y;
        ui.painter().galley(Pos2::new(x0, top), g, strong);
        ui.painter().galley(Pos2::new(right - date_g.size().x, top + 1.0), date_g, weak);
        let icons_w = if h.attachment { 20.0 } else { 0.0 } + if h.flagged { 20.0 } else { 0.0 };
        let g = one_line(ui, subject, FontId::proportional(13.5), if unread { t.text } else { weak }, right - x0 - icons_w);
        let y2 = top + fh + 5.0;
        ui.painter().galley(Pos2::new(x0, y2), g, weak);
        let mut ix = right - icons_w + 4.0;
        if h.flagged {
            ui.painter().text(Pos2::new(ix, y2 + 1.0), Align2::LEFT_TOP, ic::STAR, FontId::proportional(14.0), t.accent);
            ix += 20.0;
        }
        if h.attachment {
            ui.painter().text(Pos2::new(ix, y2 + 1.0), Align2::LEFT_TOP, ic::PAPERCLIP, FontId::proportional(14.0), weak);
        }
    }
    resp
}

enum ChipAct {
    None,
    Open,
    Save,
}

fn file_icon(mime: &str, name: &str) -> &'static str {
    let n = name.to_lowercase();
    if mime == "application/pdf" || n.ends_with(".pdf") {
        ic::FILE_PDF
    } else if mime.starts_with("image/") {
        ic::FILE_IMAGE
    } else if mime.starts_with("audio/") {
        ic::FILE_AUDIO
    } else if mime.starts_with("video/") {
        ic::FILE_VIDEO
    } else if mime.contains("zip") || mime.contains("compressed") || n.ends_with(".zip") || n.ends_with(".tar.gz") || n.ends_with(".7z") {
        ic::FILE_ZIP
    } else if mime.contains("spreadsheet") || mime.contains("excel") || n.ends_with(".xlsx") || n.ends_with(".ods") || n.ends_with(".csv") {
        ic::FILE_XLS
    } else if mime.contains("word") || mime.contains("opendocument.text") || n.ends_with(".docx") || n.ends_with(".odt") {
        ic::FILE_DOC
    } else if mime.starts_with("text/") {
        ic::FILE_TEXT
    } else {
        ic::FILE
    }
}

fn file_icon_for_name(name: &str) -> &'static str {
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    file_icon(mime.essence_str(), name)
}

fn attachment_chip(ui: &mut Ui, t: &Theme, a: &Attachment) -> ChipAct {
    let mut act = ChipAct::None;
    Frame::new()
        .fill(t.surface)
        .stroke(Stroke::new(1.0, t.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(file_icon(&a.mime, &a.name)).size(22.0).color(t.accent));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(egui::Label::new(RichText::new(&a.name).size(13.0)).truncate());
                    ui.label(RichText::new(mime::human_size(a.data.len())).size(11.5).color(t.weak));
                });
                ui.add_space(4.0);
                if ui.add(egui::Button::new(RichText::new(ic::ARROW_SQUARE_OUT).size(16.0)).frame(false)).on_hover_text("Öffnen").clicked() {
                    act = ChipAct::Open;
                }
                if ui.add(egui::Button::new(RichText::new(ic::DOWNLOAD_SIMPLE).size(16.0)).frame(false)).on_hover_text("Speichern unter …").clicked() {
                    act = ChipAct::Save;
                }
            });
        });
    act
}

/// Text mit abgesetzten Zitatblöcken.
fn body_view(ui: &mut Ui, t: &Theme, body: &str) {
    let mut block = String::new();
    let mut quoted = false;
    let flush = |ui: &mut Ui, text: &str, quoted: bool| {
        let text = text.trim_end_matches('\n');
        if text.is_empty() {
            return;
        }
        if quoted {
            let r = Frame::new().inner_margin(Margin { left: 14, right: 0, top: 2, bottom: 2 }).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text).size(14.0).color(t.weak)).selectable(true).wrap());
            });
            ui.painter().vline(r.response.rect.left() + 3.0, r.response.rect.y_range(), Stroke::new(3.0, t.accent_a(110)));
        } else {
            ui.add(egui::Label::new(RichText::new(text).size(14.5).line_height(Some(21.0))).selectable(true).wrap());
        }
    };
    for line in body.lines() {
        let q = line.starts_with('>');
        if q != quoted && !block.is_empty() {
            flush(ui, &block, quoted);
            block.clear();
        }
        quoted = q;
        let l = if q { line.trim_start_matches('>').strip_prefix(' ').unwrap_or(line.trim_start_matches('>')) } else { line };
        block.push_str(l);
        block.push('\n');
    }
    flush(ui, &block, quoted);
}

fn theme_card(ui: &mut Ui, th: &Theme, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(112.0, 82.0), Sense::click());
    let p = ui.painter();
    let outer = if selected { Stroke::new(2.0, th.accent) } else { Stroke::new(1.0, th.border) };
    p.rect_filled(rect, 10.0, th.bg);
    let side = Rect::from_min_max(rect.min, Pos2::new(rect.left() + 30.0, rect.bottom() - 22.0));
    p.rect_filled(side, CornerRadius { nw: 10, ne: 0, sw: 0, se: 0 }, th.side);
    let list = Rect::from_min_max(Pos2::new(side.right(), rect.top()), Pos2::new(rect.left() + 66.0, rect.bottom() - 22.0));
    p.rect_filled(list, 0.0, th.surface);
    for i in 0..3 {
        let y = list.top() + 10.0 + i as f32 * 14.0;
        p.rect_filled(Rect::from_min_size(Pos2::new(list.left() + 6.0, y), Vec2::new(24.0, 4.0)), 2.0, th.weak);
        if i == 0 {
            p.circle_filled(Pos2::new(list.left() + 3.0, y + 2.0), 1.8, th.accent);
        }
    }
    p.rect_filled(Rect::from_min_size(Pos2::new(side.left() + 6.0, side.top() + 10.0), Vec2::new(18.0, 5.0)), 2.0, th.accent);
    p.rect_filled(Rect::from_min_size(Pos2::new(list.right() + 6.0, rect.top() + 10.0), Vec2::new(34.0, 5.0)), 2.0, th.text);
    p.rect_filled(Rect::from_min_size(Pos2::new(list.right() + 6.0, rect.top() + 22.0), Vec2::new(28.0, 3.0)), 2.0, th.weak);
    p.text(Pos2::new(rect.center().x, rect.bottom() - 11.0), Align2::CENTER_CENTER, th.name, FontId::proportional(12.0), th.text);
    p.rect_stroke(rect, 10.0, outer, egui::StrokeKind::Inside);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Kontoformular; liefert (speichern, testen)
fn account_form(ui: &mut Ui, t: &Theme, f: &mut AccountForm, save_label: &str) -> (bool, bool) {
    let mut save = false;
    let mut test = false;
    const LABEL_W: f32 = 120.0;
    const PORT_W: f32 = 72.0;
    const ROW_H: f32 = 30.0;
    /// Eine Formularzeile: Beschriftung links, Feld(er) über die volle restliche Breite.
    /// `indent`: Einrückung des umgebenden Abschnitts, damit alle Felder an derselben Kante beginnen.
    fn row<R>(ui: &mut Ui, indent: f32, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
        let label_w = LABEL_W - indent;
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(label_w, ROW_H), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_size(Vec2::new(label_w, ROW_H));
                ui.label(label);
            });
            add(ui)
        })
        .inner
    }
    fn field(ui: &mut Ui, v: &mut String, hint: &str, password: bool, width: f32) -> egui::Response {
        ui.add_sized(
            [width.max(80.0), ROW_H],
            egui::TextEdit::singleline(v).hint_text(hint).password(password).margin(Margin::symmetric(8, 6)),
        )
    }
    fn full(ui: &Ui) -> f32 {
        ui.available_width()
    }
    fn with_port(ui: &Ui) -> f32 {
        ui.available_width() - PORT_W - ui.spacing().item_spacing.x
    }

    let mut name = f.cfg.name.clone().unwrap_or_default();
    if row(ui, 0.0, "Name", |ui| { let w = full(ui); field(ui, &mut name, "Max Mustermann", false, w) }).changed() {
        f.cfg.name = Some(name);
    }
    let r = row(ui, 0.0, "E-Mail", |ui| { let w = full(ui); field(ui, &mut f.cfg.email, "max@beispiel.de", false, w) });
    // neue Adresse: Servereinstellungen automatisch suchen (eigene Angaben werden nicht überschrieben)
    if r.lost_focus() && f.cfg.email.trim() != f.discovered_for && f.domain().is_some() && (f.auto_filled || f.cfg.imap.host.trim().is_empty()) {
        f.want_discover = true;
    }
    if f.domain().is_some() || f.discovering.is_some() {
        row(ui, 0.0, "", |ui| {
            if let Some(d) = &f.discovering {
                ui.add(egui::Spinner::new().color(t.accent).size(14.0));
                ui.label(RichText::new(format!("Suche Servereinstellungen für {} …", d.rsplit_once('@').map(|x| x.1).unwrap_or(d))).size(12.5).color(t.weak));
            } else {
                ui.vertical(|ui| {
                ui.set_max_width(ui.available_width());
                match &f.discover_msg {
                    Some(Ok(m)) => {
                        ui.add(egui::Label::new(RichText::new(format!("{} {m}", ic::CHECK_CIRCLE)).size(12.5).color(t.ok)).wrap());
                    }
                    Some(Err(e)) => {
                        ui.add(egui::Label::new(RichText::new(format!("{} {e}", ic::WARNING_CIRCLE)).size(12.5).color(t.danger)).wrap());
                    }
                    None => {}
                }
                if ui.small_button(format!("{}  Server automatisch ermitteln", ic::MAGIC_WAND)).on_hover_text("Fragt den Anbieter, die Thunderbird-Datenbank und das DNS").clicked() {
                    f.want_discover = true;
                }
                });
            }
        });
    }
    let hint = if f.cfg.imap.password_cmd.is_some() { "(über password_cmd)" } else { "" };
    row(ui, 0.0, "Passwort", |ui| { let w = full(ui); field(ui, &mut f.imap_pass, hint, true, w) });

    ui.add_space(6.0);
    let left = ui.min_rect().left();
    egui::CollapsingHeader::new(RichText::new("Server").family(bold())).default_open(!f.cfg.imap.host.is_empty() || f.result.as_ref().is_some_and(|r| r.is_err())).show(ui, |ui| {
        let indent = ui.min_rect().left() - left;
        row(ui, indent, "IMAP-Server", |ui| {
            let w = with_port(ui);
            field(ui, &mut f.cfg.imap.host, "imap.beispiel.de", false, w);
            ui.add_sized([PORT_W, ROW_H], egui::TextEdit::singleline(&mut f.imap_port).hint_text("993").margin(Margin::symmetric(8, 6)))
                .on_hover_text("IMAP-Port");
        });
        row(ui, indent, "SMTP-Server", |ui| {
            let w = with_port(ui);
            field(ui, &mut f.cfg.smtp.host, "smtp.beispiel.de", false, w);
            ui.add_sized([PORT_W, ROW_H], egui::TextEdit::singleline(&mut f.smtp_port).hint_text("465").margin(Margin::symmetric(8, 6)))
                .on_hover_text("SMTP-Port");
        });
        row(ui, indent, "Benutzername", |ui| { let w = full(ui); field(ui, &mut f.cfg.imap.user, "wie E-Mail", false, w) });
        row(ui, indent, "SMTP-Passwort", |ui| { let w = full(ui); field(ui, &mut f.smtp_pass, "wie oben", true, w) });
        ui.label(RichText::new("IMAP über TLS (993). SMTP: 465 = TLS, 587 = STARTTLS.").size(11.5).color(t.weak));
    });
    egui::CollapsingHeader::new(RichText::new("Signatur").family(bold())).show(ui, |ui| {
        ui.add_sized([ui.available_width(), 72.0], egui::TextEdit::multiline(&mut f.signature));
    });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if accent_button(ui, t, save_label).clicked() {
            save = true;
        }
        if ui.add_enabled(!f.testing, egui::Button::new("Verbindung testen")).clicked() {
            test = true;
        }
        if f.testing {
            ui.add(egui::Spinner::new().color(t.accent));
        }
    });
    match &f.result {
        Some(Ok(())) => {
            ui.label(RichText::new(format!("{} Anmeldung erfolgreich", ic::CHECK_CIRCLE)).color(t.ok));
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(format!("{} {e}", ic::WARNING_CIRCLE)).color(t.danger)).wrap());
        }
        None => {}
    }
    ui.add_space(4.0);
    ui.label(
        RichText::new(format!("Gespeichert in {} (nur für dich lesbar)", config::path().display()))
            .size(11.0)
            .color(t.weak),
    );
    (save, test)
}

fn about(ui: &mut Ui, t: &Theme) {
    ui.vertical_centered(|ui| {
        ui.add_space(8.0);
        logo(ui, 72.0, t);
        ui.add_space(6.0);
        wordmark(ui, 30.0, t);
        ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(t.weak));
        ui.add_space(10.0);
        ui.label("Schneller, stabiler Mail-Client in Rust.");
        ui.label(RichText::new("IMAP mit Push (IDLE) · SMTP · Anhänge · rustls").color(t.weak));
        ui.add_space(10.0);
        ui.label(RichText::new("Symbole: Phosphor Icons (MIT)").size(11.5).color(t.weak));
    });
}

// ---------- HTML-Ansicht ----------

impl RivetApp {
    /// Zeichnet eine HTML-Mail; liefert einen angeklickten Link.
    fn html_view(&mut self, ui: &mut Ui, acc: usize, uid: u32, m: &Message, doc: &html::Doc, allow_remote: bool) -> Option<String> {
        let t = self.theme;
        let base: f32 = 14.5;
        let prefix = format!("{}/{uid}", self.view_key(acc));
        let mut clicked: Option<String> = None;
        for b in &doc.blocks {
            let hit = match b {
                html::Block::Text { spans, kind, ctx } => {
                    if matches!(kind, html::Kind::Heading(_)) {
                        ui.add_space(6.0);
                    }
                    let r = in_ctx(ui, &t, ctx, |ui| match kind {
                        html::Kind::Item(marker) => {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.add_sized([22.0, (base * 1.45).round()], egui::Label::new(RichText::new(marker).size(base).color(t.weak)));
                                ui.vertical(|ui| rich_text(ui, &t, spans, base)).inner
                            })
                            .inner
                        }
                        html::Kind::Pre => {
                            Frame::new()
                                .fill(t.surface)
                                .stroke(Stroke::new(1.0, t.border))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    rich_text(ui, &t, spans, base * 0.92)
                                })
                                .inner
                        }
                        _ => rich_text(ui, &t, spans, base),
                    });
                    ui.add_space(6.0);
                    r
                }
                html::Block::Rule { ctx } => {
                    in_ctx(ui, &t, ctx, |ui| {
                        ui.add_space(4.0);
                        let y = ui.cursor().top();
                        ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, t.border));
                        ui.add_space(8.0);
                    });
                    None
                }
                html::Block::Row { cells, header, ctx } => {
                    let r = in_ctx(ui, &t, ctx, |ui| {
                        let mut hit = None;
                        ui.columns(cells.len().max(1), |cols| {
                            for (i, c) in cells.iter().enumerate() {
                                if let Some(l) = rich_text(&mut cols[i], &t, c, base * 0.95) {
                                    hit = Some(l);
                                }
                            }
                        });
                        if *header {
                            ui.add_space(2.0);
                            let y = ui.cursor().top();
                            ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, t.border));
                        }
                        hit
                    });
                    ui.add_space(4.0);
                    r
                }
                html::Block::Image { src, width, height, alt, link, ctx } => {
                    let images = &mut self.images;
                    let r = in_ctx(ui, &t, ctx, |ui| {
                        html_image(ui, &t, images, m, &prefix, src, (*width, *height), alt, link.as_deref(), allow_remote)
                    });
                    ui.add_space(6.0);
                    r
                }
            };
            if hit.is_some() {
                clicked = hit;
            }
        }
        clicked
    }

    /// Link aus einer Mail öffnen: Webseiten im Browser, mailto: im Verfassen-Fenster.
    /// Suchleiste für die Suche in der angezeigten Mail
    fn find_bar(&mut self, ui: &mut Ui) {
        let Some(mut text) = self.find.take() else { return };
        let t = self.theme;
        let mut close = false;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(ic::MAGNIFYING_GLASS).color(t.weak));
            let r = ui.add(egui::TextEdit::singleline(&mut text).hint_text("In Nachricht suchen").desired_width(240.0));
            if std::mem::take(&mut self.find_focus) {
                r.request_focus();
            }
            if r.changed() {
                self.live.find(&text, false);
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let back = ui.input(|i| i.modifiers.shift);
                self.live.find(&text, back);
                r.request_focus();
            }
            if ui.input(|i| i.key_pressed(Key::Escape)) && (r.has_focus() || r.lost_focus()) {
                close = true;
            }
            if ui.small_button(ic::CARET_UP).on_hover_text("Vorheriger Treffer (Umschalt+Enter)").clicked() {
                self.live.find(&text, true);
            }
            if ui.small_button(ic::CARET_DOWN).on_hover_text("Nächster Treffer (Enter, F3)").clicked() {
                self.live.find(&text, false);
            }
            let info = match self.live.found {
                _ if text.is_empty() => String::new(),
                Some(0) => "Keine Treffer".into(),
                Some(1) => "1 Treffer".into(),
                Some(n) if n >= 10_000 => "viele Treffer".into(),
                Some(n) => format!("{n} Treffer"),
                None => String::new(),
            };
            ui.label(RichText::new(info).size(12.5).color(t.weak));
            if ui.small_button(ic::X).on_hover_text("Suche schließen (Esc)").clicked() {
                close = true;
            }
        });
        if close {
            self.live.find("", false);
        } else {
            self.find = Some(text);
        }
    }

    /// Mail originalgetreu (WebKit) anzeigen. `None` → eingebauten Renderer verwenden.
    fn web_view(&mut self, ui: &mut Ui, acc: usize, uid: u32, m: &Message, allow: bool) -> Option<Option<String>> {
        let src = m.html_src.clone()?;
        let width = ui.available_width().floor().max(200.0);
        let zoom = ui.ctx().pixels_per_point();
        let key: web::Key = (self.view_key(acc), uid, allow);
        let page = match self.web.get(&key, width as u32, zoom, || web::prepare(&src, &m.inline, allow)) {
            web::Show::Page(p) => p,
            web::Show::Pending | web::Show::Fallback => return None,
        };
        let [pw, ph] = page.size;
        // Punkte pro Bildpixel; zu breite Mails werden auf die verfügbare Breite verkleinert
        let s = (pw as f32 / page.zoom).min(width) / pw as f32;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, ph as f32 * s), Sense::click());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            p.rect_filled(Rect::from_min_size(rect.min, Vec2::new(pw as f32 * s, rect.height())), CornerRadius::same(4), Color32::WHITE);
            for (tex, y, h) in &page.tiles {
                let r = Rect::from_min_size(rect.min + Vec2::new(0.0, *y as f32 * s), Vec2::new(pw as f32 * s, *h as f32 * s));
                if ui.is_rect_visible(r) {
                    p.image(tex.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                }
            }
        }
        let at = |pos: egui::Pos2| -> Option<String> {
            let px = ((pos - rect.min) / s).to_pos2();
            // kleinste passende Fläche gewinnt (Link im Bild im Link …)
            page.links.iter().filter(|(r, _)| r.contains(px)).min_by(|a, b| a.0.area().total_cmp(&b.0.area())).map(|(_, l)| l.clone())
        };
        let mut clicked = None;
        let hover = resp.hover_pos().and_then(at);
        if let Some(l) = &hover {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                clicked = Some(l.clone());
            }
        }
        let id = resp.id.with("link");
        if resp.secondary_clicked() {
            ui.data_mut(|d| d.insert_temp(id, hover.clone()));
        }
        let resp = match &hover {
            Some(l) => resp.on_hover_text_at_pointer(link_tooltip(l)),
            None => resp,
        };
        resp.context_menu(|ui| {
            let link: Option<String> = ui.data(|d| d.get_temp(id)).flatten();
            if let Some(l) = link {
                if ui.button("Link öffnen").clicked() {
                    clicked = Some(l.clone());
                    ui.close();
                }
                if ui.button("Link kopieren").clicked() {
                    ui.ctx().copy_text(l);
                    ui.close();
                }
                ui.separator();
            }
            if ui.button("Text der Nachricht kopieren").clicked() {
                ui.ctx().copy_text(m.body.clone());
                ui.close();
            }
        });
        if page.cut {
            ui.add_space(8.0);
            ui.label(RichText::new("Die Nachricht ist sehr lang – den Rest zeigt die Textansicht.").size(12.5).color(self.theme.weak));
        }
        Some(clicked)
    }

    fn open_link(&mut self, url: &str) {
        let url = url.trim();
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("mailto:") {
            // von dem Konto, dessen Mail gerade gelesen wird
            let acc = self.selected.map(|m| m.0).unwrap_or_else(|| self.default_acc());
            let Some(a) = self.accts.get(acc) else { return };
            let (to, subject) = parse_mailto(url);
            let mut d = smtp::new_draft(&a.cfg);
            d.to = to;
            d.subject = subject;
            self.compose(acc, d);
        } else if lower.starts_with("https://") || lower.starts_with("http://") {
            self.ctx.open_url(egui::OpenUrl::new_tab(url));
        } else {
            self.info(format!("{} Link nicht geöffnet (nur http, https und mailto)", ic::WARNING_CIRCLE));
        }
    }
}

/// Einrückung (Listen), Zitatbalken und Ausrichtung eines HTML-Blocks
fn in_ctx<R>(ui: &mut Ui, t: &Theme, ctx: &html::Ctx, f: impl FnOnce(&mut Ui) -> R) -> R {
    let quotes = ctx.quote.min(4) as usize;
    let left = quotes as f32 * 14.0 + ctx.indent.min(6) as f32 * 20.0;
    let align = match ctx.align {
        html::Align::Left => Align::Min,
        html::Align::Center => Align::Center,
        html::Align::Right => Align::Max,
    };
    if left == 0.0 && align == Align::Min {
        return f(ui);
    }
    let spacing = ui.spacing().item_spacing;
    let r = ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if left > 0.0 {
            ui.add_space(left);
        }
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 0.0), Layout::top_down(align), |ui| {
            ui.spacing_mut().item_spacing = spacing;
            f(ui)
        })
        .inner
    });
    for i in 0..quotes {
        let x = r.response.rect.left() + 3.0 + i as f32 * 14.0;
        ui.painter().vline(x, r.response.rect.y_range(), Stroke::new(3.0, t.accent_a(110)));
    }
    r.inner
}

/// Formatierter, markierbarer Absatz; liefert einen angeklickten Link.
fn rich_text(ui: &mut Ui, t: &Theme, spans: &[html::Span], base: f32) -> Option<String> {
    let mut job = LayoutJob::default();
    let mut links: Vec<Option<Arc<str>>> = vec![];
    for s in spans.iter().filter(|s| !s.text.is_empty()) {
        let st = &s.style;
        let size = (base * st.size).clamp(10.0, 34.0);
        let family = if st.mono {
            egui::FontFamily::Monospace
        } else if st.bold {
            bold()
        } else {
            egui::FontFamily::Proportional
        };
        let color = if st.link.is_some() { t.accent } else { st.color.map(|c| readable(c, t)).unwrap_or(t.text) };
        let line = Stroke::new(1.0, color);
        job.append(
            &s.text,
            0.0,
            egui::TextFormat {
                font_id: FontId::new(size, family),
                color,
                italics: st.italic,
                underline: if st.underline || st.link.is_some() { line } else { Stroke::NONE },
                strikethrough: if st.strike { line } else { Stroke::NONE },
                line_height: Some((size * 1.45).round()),
                ..Default::default()
            },
        );
        links.push(st.link.clone());
    }
    if job.text.is_empty() {
        return None;
    }
    let (pos, galley, resp) = egui::Label::new(job).selectable(true).sense(Sense::click()).wrap().layout_in_ui(ui);
    let link = resp.hover_pos().and_then(|p| link_at(&galley, p - pos, &links));
    if ui.is_rect_visible(resp.rect) {
        egui::text_selection::LabelSelectionState::label_text_selection(ui, &resp, pos, galley, t.text, Stroke::NONE);
    }
    let link = link?;
    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    let clicked = resp.clicked();
    resp.on_hover_text_at_pointer(link_tooltip(&link));
    clicked.then(|| link.to_string())
}

/// Link unter dem Mauszeiger (Position relativ zum Textlayout)
fn link_at(g: &egui::Galley, rel: Vec2, links: &[Option<Arc<str>>]) -> Option<Arc<str>> {
    if !g.rect.expand(1.0).contains(rel.to_pos2()) {
        return None;
    }
    let total = g.job.text.chars().count();
    let ci = g.cursor_from_pos(rel).index.0.min(total.saturating_sub(1));
    let mut acc = 0;
    for (i, sec) in g.job.sections.iter().enumerate() {
        let n = g.job.text.get(sec.byte_range.start.0..sec.byte_range.end.0).map(|s| s.chars().count()).unwrap_or(0);
        if ci < acc + n {
            return links.get(i).cloned().flatten();
        }
        acc += n;
    }
    None
}

/// Tooltip zeigt immer das echte Ziel (Schutz vor irreführenden Linktexten)
fn link_tooltip(link: &str) -> String {
    let shown: String = link.chars().take(160).collect();
    let more = if link.chars().count() > 160 { "…" } else { "" };
    if link.to_ascii_lowercase().starts_with("mailto:") {
        format!("{}  E-Mail an {}", ic::ENVELOPE_SIMPLE, parse_mailto(link).0)
    } else {
        format!("{}  {shown}{more}", ic::ARROW_SQUARE_OUT)
    }
}

#[allow(clippy::too_many_arguments)]
fn html_image(
    ui: &mut Ui,
    t: &Theme,
    images: &mut Images,
    m: &Message,
    prefix: &str,
    src: &html::ImgSrc,
    (width, height): (Option<f32>, Option<f32>),
    alt: &str,
    link: Option<&str>,
    allow_remote: bool,
) -> Option<String> {
    use images::{Source, State};
    let state = match src {
        html::ImgSrc::Cid(c) => m.inline.get(c).cloned().map(|b| images.get(&format!("{prefix}#cid:{c}"), move || Source::Bytes(b))),
        html::ImgSrc::Data(d) => {
            let d2 = d.clone();
            Some(images.get(&format!("{prefix}#data:{:p}", Arc::as_ptr(d)), move || Source::Bytes(d2)))
        }
        html::ImgSrc::Remote(u) if allow_remote => {
            let u2 = u.clone();
            Some(images.get(u, move || Source::Url(u2)))
        }
        html::ImgSrc::Remote(_) => None,
    };
    match state {
        Some(State::Ready(tex)) => {
            let nat = tex.resolution_vec2();
            let mut size = match (width, height) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Vec2::new(w, h),
                (Some(w), _) if w > 0.0 => Vec2::new(w, w * nat.y / nat.x.max(1.0)),
                (_, Some(h)) if h > 0.0 => Vec2::new(h * nat.x / nat.y.max(1.0), h),
                _ => nat,
            };
            let maxw = ui.available_width().max(1.0);
            if size.x > maxw {
                size *= maxw / size.x;
            }
            let resp = ui.add(egui::Image::new((tex.id(), size)).corner_radius(CornerRadius::same(2)).sense(Sense::click()));
            if !alt.is_empty() && link.is_none() {
                resp.clone().on_hover_text(alt);
            }
            if let Some(l) = link {
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let clicked = resp.clicked();
                resp.on_hover_text_at_pointer(link_tooltip(l));
                if clicked {
                    return Some(l.to_string());
                }
            }
        }
        Some(State::Loading) => {
            let w = width.unwrap_or(160.0).clamp(24.0, ui.available_width().max(24.0));
            let h = height.unwrap_or(60.0).clamp(24.0, 400.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
            ui.painter().rect_filled(rect, 6.0, t.surface);
            ui.put(Rect::from_center_size(rect.center(), Vec2::splat(18.0)), egui::Spinner::new().color(t.weak));
        }
        _ => {
            if !alt.is_empty() {
                ui.add(egui::Label::new(RichText::new(format!("{} {alt}", ic::IMAGE)).size(13.0).italics().color(t.weak)).wrap());
            }
        }
    }
    None
}

/// Mail-Farben nur übernehmen, wenn sie auf dem aktuellen Hintergrund lesbar sind
fn readable(c: [u8; 3], t: &Theme) -> Color32 {
    let col = Color32::from_rgb(c[0], c[1], c[2]);
    if contrast(col, t.bg) >= 3.0 {
        col
    } else {
        t.text
    }
}

fn contrast(a: Color32, b: Color32) -> f32 {
    fn lum(c: Color32) -> f32 {
        let f = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// "mailto:a@b.de?subject=Hallo%20Welt" → ("a@b.de", "Hallo Welt")
fn parse_mailto(url: &str) -> (String, String) {
    let rest = url.get(7..).unwrap_or("");
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut subject = String::new();
    for kv in query.split('&') {
        if let Some((k, v)) = kv.split_once('=') {
            if k.eq_ignore_ascii_case("subject") {
                subject = percent_decode(v);
            }
        }
    }
    (mime::clean_line(&percent_decode(addr)), mime::clean_line(&subject))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod color_tests {
    use super::*;

    /// relative Leuchtdichte nach WCAG
    fn lum(c: Color32) -> f32 {
        let f = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    #[test]
    fn sender_colors() {
        assert_eq!(sender_color("A", "a@mail.github.com"), sender_color("B", "noreply@github.com"));
        assert_eq!(sender_color("A", "a@shop.example.co.uk"), sender_color("B", "b@example.co.uk"));
        assert_ne!(sender_color("A", "a@github.com"), sender_color("A", "a@gitlab.com"));
        // jeder Farbton: weder zu hell noch zu dunkel, weiße Schrift lesbar (Kontrast ≥ 4,5)
        for h in 0..360 {
            let c = oklch(0.54, 0.135, h as f32);
            let y = lum(c);
            let contrast = 1.05 / (y + 0.05);
            assert!(contrast >= 4.5 && y > 0.08, "Farbton {h}: {c:?} Kontrast {contrast:.2}");
        }
    }
}

#[cfg(test)]
mod html_view_tests {
    use super::*;

    #[test]
    fn mailto_and_contrast() {
        assert_eq!(parse_mailto("mailto:a%40b.de?subject=Hallo%20Welt&body=x"), ("a@b.de".into(), "Hallo Welt".into()));
        assert_eq!(parse_mailto("mailto:x@y.z"), ("x@y.z".into(), String::new()));
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%ä%C3%A4"), "%ää"); // kein Schnitt mitten im Zeichen
        assert!(contrast(Color32::BLACK, Color32::WHITE) > 20.0);
        assert!(contrast(Color32::BLACK, Color32::from_rgb(28, 25, 23)) < 3.0);
    }
}
