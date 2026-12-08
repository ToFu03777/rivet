use crate::config::Config;
use crate::mime::{join_quoted, Addr, Message as Mail};
use anyhow::{bail, Context, Result};
use lettre::{
    message::{header::ContentType, Attachment, Mailbox, Mailboxes, MultiPart, SinglePart},
    transport::smtp::authentication::Credentials,
    Message, SmtpTransport, Transport,
};
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Obergrenze pro Nachricht (die meisten Server erlauben 25–50 MB inkl. Base64-Aufschlag).
pub const MAX_ATTACH_BYTES: u64 = 25 * 1024 * 1024;

#[derive(Clone)]
pub enum AttachSrc {
    File(PathBuf),
    /// z. B. beim Weiterleiten übernommene Anhänge
    Bytes { name: String, mime: String, data: std::sync::Arc<Vec<u8>> },
}

impl AttachSrc {
    pub fn name(&self) -> String {
        match self {
            AttachSrc::File(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            AttachSrc::Bytes { name, .. } => name.clone(),
        }
    }
    pub fn size(&self) -> u64 {
        match self {
            AttachSrc::File(p) => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
            AttachSrc::Bytes { data, .. } => data.len() as u64,
        }
    }
}

#[derive(Default, Clone)]
pub struct Draft {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<AttachSrc>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// automatische Antwort einer Regel (Kopfzeile „Auto-Submitted: auto-replied“)
    pub auto_reply: bool,
}

/// RFC 3834: kennzeichnet automatische Antworten, damit andere Systeme nicht zurückantworten
#[derive(Clone)]
struct AutoSubmitted;

impl lettre::message::header::Header for AutoSubmitted {
    fn name() -> lettre::message::header::HeaderName {
        lettre::message::header::HeaderName::new_from_ascii_str("Auto-Submitted")
    }
    fn parse(_: &str) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(AutoSubmitted)
    }
    fn display(&self) -> lettre::message::header::HeaderValue {
        lettre::message::header::HeaderValue::new(Self::name(), "auto-replied".into())
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Reply,
    ReplyAll,
    Forward,
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.to.trim().is_empty()
            && self.cc.trim().is_empty()
            && self.bcc.trim().is_empty()
            && self.subject.trim().is_empty()
            && self.body.trim().is_empty()
            && self.attachments.is_empty()
    }
}

pub fn signature(cfg: &Config) -> String {
    match &cfg.signature {
        Some(s) if !s.trim().is_empty() => format!("\n\n-- \n{}", s.trim_end()),
        _ => String::new(),
    }
}

pub fn new_draft(cfg: &Config) -> Draft {
    Draft { body: signature(cfg), ..Default::default() }
}

fn prefix(p: &str, subject: &str, known: &[&str]) -> String {
    let l = subject.to_lowercase();
    if known.iter().any(|k| l.starts_with(k)) {
        subject.to_string()
    } else {
        format!("{p}{subject}")
    }
}

pub fn respond(cfg: &Config, m: &Mail, kind: Kind) -> Draft {
    let from = crate::mime::join_display(&m.from);
    if kind == Kind::Forward {
        return Draft {
            subject: prefix("Fwd: ", &m.subject, &["fwd:", "fw:", "wg:"]),
            body: format!(
                "{}\n\n---------- Weitergeleitete Nachricht ----------\nVon: {}\nDatum: {}\nBetreff: {}\nAn: {}\n\n{}",
                signature(cfg),
                from,
                m.date,
                m.subject,
                crate::mime::join_display(&m.to),
                m.body
            ),
            attachments: m
                .attachments
                .iter()
                .map(|a| AttachSrc::Bytes {
                    name: a.safe_name(),
                    mime: a.mime.clone(),
                    data: std::sync::Arc::new(a.data.clone()),
                })
                .collect(),
            ..Default::default()
        };
    }
    let to_addrs: &[Addr] = if m.reply_to.is_empty() { &m.from } else { &m.reply_to };
    let mut cc = vec![];
    if kind == Kind::ReplyAll {
        let me = cfg.email.to_lowercase();
        for a in m.to.iter().chain(m.cc.iter()) {
            let e = a.email.to_lowercase();
            let dup = e == me
                || to_addrs.iter().any(|t| t.email.to_lowercase() == e)
                || cc.iter().any(|c: &Addr| c.email.to_lowercase() == e);
            if !dup {
                cc.push(a.clone());
            }
        }
    }
    let mut quoted = String::new();
    for l in m.body.lines() {
        quoted.push('>');
        if !l.is_empty() && !l.starts_with('>') {
            quoted.push(' ');
        }
        quoted.push_str(l);
        quoted.push('\n');
    }
    let (in_reply_to, references) = if m.message_id.is_empty() {
        (None, None)
    } else {
        (
            Some(m.message_id.clone()),
            Some(format!("{} {}", m.references, m.message_id).trim().to_string()),
        )
    };
    Draft {
        to: join_quoted(to_addrs),
        cc: join_quoted(&cc),
        bcc: String::new(),
        subject: prefix("Re: ", &m.subject, &["re:", "aw:"]),
        body: format!("{}\n\nAm {} schrieb {}:\n{}", signature(cfg), m.date, from, quoted),
        attachments: vec![],
        in_reply_to,
        references,
        auto_reply: false,
    }
}

fn content_type(mime: &str) -> ContentType {
    ContentType::parse(mime).unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("gültig"))
}

pub fn build(cfg: &Config, d: &Draft) -> Result<Message> {
    let from = Mailbox::new(
        cfg.name.clone().filter(|n| !n.trim().is_empty()),
        cfg.email.trim().parse().with_context(|| format!("Ungültige Absenderadresse {}", cfg.email))?,
    );
    let domain = cfg.email.rsplit('@').next().unwrap_or("localhost");
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let msg_id = format!("<{nanos:x}.{}.rivet@{domain}>", std::process::id());

    let mut b = Message::builder()
        .from(from)
        .subject(d.subject.trim())
        .date_now()
        .message_id(Some(msg_id));
    let mut n = 0;
    for (field, kind) in [(&d.to, 0), (&d.cc, 1), (&d.bcc, 2)] {
        let f = field.trim().trim_end_matches([',', ';']).replace(';', ",");
        let f = f.trim();
        if f.is_empty() {
            continue;
        }
        let list: Mailboxes = f.parse().with_context(|| format!("Ungültige Adresse(n): {f}"))?;
        for m in list {
            n += 1;
            b = match kind {
                0 => b.to(m),
                1 => b.cc(m),
                _ => b.bcc(m),
            };
        }
    }
    if n == 0 {
        bail!("Kein Empfänger angegeben");
    }
    if let Some(x) = &d.in_reply_to {
        b = b.in_reply_to(x.clone());
    }
    if let Some(x) = &d.references {
        b = b.references(x.clone());
    }
    if d.auto_reply {
        b = b.header(AutoSubmitted);
    }

    if d.attachments.is_empty() {
        return Ok(b.header(ContentType::TEXT_PLAIN).body(d.body.clone())?);
    }
    let total: u64 = d.attachments.iter().map(AttachSrc::size).sum();
    if total > MAX_ATTACH_BYTES {
        bail!(
            "Anhänge zu groß ({}), höchstens {} möglich",
            crate::mime::human_size(total as usize),
            crate::mime::human_size(MAX_ATTACH_BYTES as usize)
        );
    }
    let mut mp = MultiPart::mixed().singlepart(SinglePart::plain(d.body.clone()));
    for a in &d.attachments {
        let (name, mime, data) = match a {
            AttachSrc::File(p) => {
                let data = std::fs::read(p).with_context(|| format!("Anhang {} nicht lesbar", p.display()))?;
                let mime = mime_guess::from_path(p).first_or_octet_stream().essence_str().to_string();
                (a.name(), mime, data)
            }
            AttachSrc::Bytes { name, mime, data } => (name.clone(), mime.clone(), data.as_ref().clone()),
        };
        mp = mp.singlepart(Attachment::new(name).body(data, content_type(&mime)));
    }
    Ok(b.multipart(mp)?)
}

pub fn send(cfg: &Config, password: &str, msg: &Message) -> Result<()> {
    let port = cfg.smtp.port.unwrap_or(465);
    let starttls = cfg.smtp.starttls.unwrap_or(port == 587);
    if crate::backend::test_plain(&cfg.smtp.host) {
        let m = SmtpTransport::builder_dangerous(&cfg.smtp.host).port(port).build();
        m.send(msg).context("SMTP")?;
        return Ok(());
    }
    let builder = if starttls {
        SmtpTransport::starttls_relay(&cfg.smtp.host)?
    } else {
        SmtpTransport::relay(&cfg.smtp.host)?
    };
    let mailer = builder
        .port(port)
        .credentials(Credentials::new(cfg.smtp.user.clone(), password.to_string()))
        .timeout(Some(Duration::from_secs(60)))
        .build();
    mailer.send(msg).map_err(|e| smtp_error(&cfg.smtp.host, port, &e))?;
    Ok(())
}

/// Verständliche Meldung statt der doppelt verketteten Fehlerkette von lettre
fn smtp_error(host: &str, port: u16, e: &lettre::transport::smtp::Error) -> anyhow::Error {
    use std::error::Error as _;
    let mut detail = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        detail = s.to_string();
        src = s.source();
    }
    let l = detail.to_lowercase();
    if l.contains("lookup address") || l.contains("name or service not known") || l.contains("no such host") {
        anyhow::anyhow!("SMTP-Server „{host}“ wurde nicht gefunden – bitte in den Einstellungen unter Konten → Server prüfen")
    } else if l.contains("refused") {
        anyhow::anyhow!("SMTP-Server {host}:{port} lehnt die Verbindung ab – Port prüfen (465 = TLS, 587 = STARTTLS)")
    } else if e.is_permanent() && (l.contains("auth") || l.contains("535")) {
        anyhow::anyhow!("SMTP-Anmeldung bei {host} fehlgeschlagen – Benutzername/Passwort prüfen")
    } else {
        anyhow::anyhow!("SMTP {host}:{port}: {detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config { email: "me@example.com".into(), ..Default::default() }
    }

    #[test]
    fn build_with_attachment() {
        let d = Draft {
            to: "\"Müller, Hans\" <h@x.de>; b@c.de".into(),
            subject: "Hallo".into(),
            body: "Text".into(),
            attachments: vec![AttachSrc::Bytes {
                name: "a.bin".into(),
                mime: "application/octet-stream".into(),
                data: std::sync::Arc::new(vec![0, 1, 2, 255, 13, 10, 7]),
            }],
            ..Default::default()
        };
        let m = build(&cfg(), &d).unwrap();
        let raw = String::from_utf8_lossy(&m.formatted()).into_owned();
        assert!(raw.contains("multipart/mixed"));
        assert!(raw.contains("filename=\"a.bin\""));
        let parsed = crate::mime::parse(&m.formatted());
        assert_eq!(parsed.to.len(), 2);
        assert_eq!(parsed.attachments[0].data, vec![0, 1, 2, 255, 13, 10, 7]);
    }

    #[test]
    fn auto_reply_header() {
        let d = Draft { to: "a@b.de".into(), subject: "Re: x".into(), body: "y".into(), auto_reply: true, ..Default::default() };
        let raw = String::from_utf8_lossy(&build(&cfg(), &d).unwrap().formatted()).into_owned();
        assert!(raw.contains("Auto-Submitted: auto-replied"), "{raw}");
    }

    #[test]
    fn no_recipient() {
        assert!(build(&cfg(), &Draft { body: "x".into(), ..Default::default() }).is_err());
    }
}
