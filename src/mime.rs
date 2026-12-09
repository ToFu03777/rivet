//! MIME-Parsing, Text-Extraktion und Hilfsfunktionen. Alles hier ist panikfrei
//! gegenüber beliebigem (auch kaputtem) Input.

use std::{collections::HashMap, sync::Arc};
use mailparse::{addrparse_header, parse_headers, parse_mail, DispositionType, MailAddr, MailHeaderMap, ParsedMail};

#[derive(Default, Clone, Debug)]
pub struct Addr {
    pub name: Option<String>,
    pub email: String,
}

impl Addr {
    /// Für Header/Entwürfe: `"Name" <mail>`
    pub fn quoted(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => format!("\"{}\" <{}>", n.replace(['"', '\\'], ""), self.email),
            _ => self.email.clone(),
        }
    }
    /// Für die Anzeige: `Name <mail>`
    pub fn display(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => format!("{} <{}>", n, self.email),
            _ => self.email.clone(),
        }
    }
    pub fn short(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => n.clone(),
            _ => self.email.clone(),
        }
    }
}

pub fn join_display(v: &[Addr]) -> String {
    v.iter().map(Addr::display).collect::<Vec<_>>().join(", ")
}
pub fn join_quoted(v: &[Addr]) -> String {
    v.iter().map(Addr::quoted).collect::<Vec<_>>().join(", ")
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub data: Vec<u8>,
}

impl Attachment {
    /// Dateiname ohne Pfadanteile und Steuerzeichen – sicher zum Speichern.
    pub fn safe_name(&self) -> String {
        let base = self.name.rsplit(['/', '\\']).next().unwrap_or("");
        let n: String = base.chars().filter(|c| !c.is_control()).collect();
        let n = n.trim().trim_start_matches('.').to_string();
        if n.is_empty() {
            "anhang".into()
        } else {
            n
        }
    }
}

pub fn human_size(n: usize) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

#[derive(Default, Clone, Debug)]
pub struct Message {
    pub from: Vec<Addr>,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub reply_to: Vec<Addr>,
    pub date: String,
    pub subject: String,
    pub message_id: String,
    pub references: String,
    pub body: String,
    /// Aufbereitetes HTML, falls die Mail einen HTML-Teil hat
    pub html: Option<Arc<crate::html::Doc>>,
    /// Original-HTML für die Darstellung mit WebKit
    pub html_src: Option<Arc<str>>,
    /// Externe Inhalte außerhalb von <img> (CSS-Hintergründe, Stylesheets, Schriften)
    pub remote_extras: usize,
    /// Eingebettete Teile mit Content-ID (klein geschrieben, ohne <>), z. B. Bilder im HTML
    pub inline: HashMap<String, Arc<Vec<u8>>>,
    pub attachments: Vec<Attachment>,
    /// unveränderte Nachricht (für „Quelltext anzeigen“)
    pub raw: Arc<Vec<u8>>,
    #[allow(dead_code)]
    pub lines: usize,
}

fn addrs(h: &[mailparse::MailHeader], key: &str) -> Vec<Addr> {
    let Some(hdr) = h.get_first_header(key) else { return vec![] };
    match addrparse_header(hdr) {
        Ok(list) => {
            let mut out = vec![];
            for a in list.iter() {
                match a {
                    MailAddr::Single(s) => out.push(Addr { name: s.display_name.as_deref().map(clean_line), email: s.addr.clone() }),
                    MailAddr::Group(g) => {
                        for s in &g.addrs {
                            out.push(Addr { name: s.display_name.as_deref().map(clean_line), email: s.addr.clone() });
                        }
                    }
                }
            }
            out
        }
        // kaputter Header: Rohwert anzeigen statt verlieren
        Err(_) => vec![Addr { name: None, email: clean_line(&hdr.get_value()) }],
    }
}

pub struct Summary {
    pub from: String,
    pub from_email: String,
    pub subject: String,
    pub date: String,
    pub ts: i64,
    pub attachment: bool,
    /// Empfänger (An und Cc) als „Name <adresse>, …“ – für Regeln
    pub to: String,
    pub reply_to: String,
    pub message_id: String,
    pub references: String,
    /// Newsletter, Mailingliste oder automatisch erzeugt (keine automatische Antwort)
    pub automated: bool,
}

/// Kurzinfo für die Nachrichtenliste
pub fn summary(raw: &[u8]) -> Summary {
    let Ok((h, _)) = parse_headers(raw) else {
        return Summary {
            from: "?".into(),
            from_email: String::new(),
            subject: "(Header nicht lesbar)".into(),
            date: String::new(),
            ts: 0,
            attachment: false,
            to: String::new(),
            reply_to: String::new(),
            message_id: String::new(),
            references: String::new(),
            automated: true,
        };
    };
    let rcpt: Vec<String> = addrs(&h, "To")
        .into_iter()
        .chain(addrs(&h, "Cc"))
        .map(|a| match a.name.filter(|n| !n.trim().is_empty()) {
            Some(n) => format!("{n} <{}>", a.email),
            None => a.email,
        })
        .collect();
    let val = |k: &str| h.get_first_value(k).map(|v| v.trim().to_ascii_lowercase());
    let automated = val("Auto-Submitted").is_some_and(|v| v != "no")
        || val("List-Id").is_some()
        || val("List-Unsubscribe").is_some()
        || val("Precedence").is_some_and(|v| matches!(v.as_str(), "bulk" | "list" | "junk"))
        || val("X-Auto-Response-Suppress").is_some_and(|v| v.contains("all") || v.contains("oof") || v.contains("autoreply"))
        || val("Return-Path").is_some_and(|v| v == "<>")
        || val("X-Autoreply").is_some()
        || val("X-Autorespond").is_some();
    let first = addrs(&h, "From").into_iter().next().unwrap_or_default();
    let subject = h.get_first_value("Subject").map(|s| clean_line(&s)).unwrap_or_default();
    let ts = h
        .get_first_value("Date")
        .and_then(|d| mailparse::dateparse(&d).ok())
        .unwrap_or(0);
    let ctype = h.get_first_value("Content-Type").unwrap_or_default().to_ascii_lowercase();
    Summary {
        from: first.short(),
        from_email: first.email,
        subject,
        date: fmt_date_short(ts),
        ts,
        attachment: ctype.starts_with("multipart/mixed"),
        to: rcpt.join(", "),
        reply_to: addrs(&h, "Reply-To").into_iter().next().map(|a| a.email).unwrap_or_default(),
        message_id: h.get_first_value("Message-ID").map(|v| v.trim().to_string()).unwrap_or_default(),
        references: h.get_first_value("References").map(|v| clean_line(&v)).unwrap_or_default(),
        automated,
    }
}

/// Kurzform für die Liste: heute "14:05", gestern "Gestern", diese Woche "Mo", dieses Jahr "5. Dez", sonst "05.12.25"
pub fn fmt_date_short(ts: i64) -> String {
    use chrono::{Datelike, Local};
    if ts == 0 {
        return String::new();
    }
    let Some(d) = chrono::DateTime::from_timestamp(ts, 0).map(|d| d.with_timezone(&Local)) else { return String::new() };
    let now = Local::now();
    let days = (now.date_naive() - d.date_naive()).num_days();
    const WD: [&str; 7] = ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];
    const MON: [&str; 12] = ["Jan", "Feb", "März", "Apr", "Mai", "Juni", "Juli", "Aug", "Sep", "Okt", "Nov", "Dez"];
    match days {
        0 => d.format("%H:%M").to_string(),
        1 => "Gestern".into(),
        2..=6 => WD[d.weekday().num_days_from_monday() as usize].into(),
        _ if d.year() == now.year() => format!("{}. {}", d.day(), MON[d.month0() as usize]),
        _ => d.format("%d.%m.%y").to_string(),
    }
}

pub fn fmt_date(ts: i64) -> String {
    if ts == 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%d.%m.%y %H:%M").to_string())
        .unwrap_or_default()
}

pub fn parse(raw: &[u8]) -> Message {
    let mail = match parse_mail(raw) {
        Ok(m) => m,
        Err(e) => {
            let body = sanitize(&format!("(MIME nicht lesbar: {e})\n\n{}", String::from_utf8_lossy(raw)));
            let lines = body.lines().count();
            return Message { body, lines, raw: Arc::new(raw.to_vec()), ..Default::default() };
        }
    };
    let h = &mail.headers;
    let get = |k: &str| h.get_first_value(k).map(|v| clean_line(&v)).unwrap_or_default();

    let mut plain = None;
    let mut html = None;
    let mut found = vec![];
    let mut inline = HashMap::new();
    walk(&mail, &mut plain, &mut html, &mut found, &mut inline, 0);

    let doc = html.as_deref().map(crate::html::Doc::parse).filter(|d| !d.is_empty());
    // im HTML angezeigte Bilder nicht zusätzlich als Anhang führen
    let shown: Vec<&str> = doc.as_ref().map(|d| d.cids()).unwrap_or_default();
    let attachments = found
        .into_iter()
        .filter(|(_, cid)| !cid.as_deref().is_some_and(|c| shown.contains(&c)))
        .map(|(a, _)| a)
        .collect();

    let body = match (plain, &html) {
        (Some(p), _) if !p.trim().is_empty() => p,
        (_, Some(h)) => html_to_text(h),
        (Some(p), None) => p,
        (None, None) => String::from("(kein Textinhalt)"),
    };
    let body = sanitize(&body);
    let lines = body.lines().count();
    let ts = h.get_first_value("Date").and_then(|d| mailparse::dateparse(&d).ok()).unwrap_or(0);
    let date = if ts != 0 { fmt_date(ts) } else { get("Date") };

    Message {
        from: addrs(h, "From"),
        to: addrs(h, "To"),
        cc: addrs(h, "Cc"),
        reply_to: addrs(h, "Reply-To"),
        date,
        subject: get("Subject"),
        message_id: get("Message-ID"),
        references: get("References"),
        body,
        html: doc.map(Arc::new),
        remote_extras: html.as_deref().map_or(0, crate::web::count_remote_extras),
        html_src: html.map(Arc::from),
        inline,
        attachments,
        raw: Arc::new(raw.to_vec()),
        lines,
    }
}

fn attachment(p: &ParsedMail, name: Option<String>) -> Attachment {
    Attachment {
        name: name.map(|n| clean_line(&n)).unwrap_or_else(|| "unbenannt".into()),
        mime: p.ctype.mimetype.clone(),
        data: p.get_body_raw().unwrap_or_default(),
    }
}

type Found = Vec<(Attachment, Option<String>)>;

fn walk(p: &ParsedMail, plain: &mut Option<String>, html: &mut Option<String>, att: &mut Found, inline: &mut HashMap<String, Arc<Vec<u8>>>, depth: usize) {
    if depth > 32 {
        return; // Schutz gegen pathologisch verschachtelte Mails
    }
    let disp = p.get_content_disposition();
    let filename = disp
        .params
        .get("filename")
        .or_else(|| p.ctype.params.get("name"))
        .cloned();
    let cid = p
        .headers
        .get_first_value("Content-ID")
        .map(|c| c.trim().trim_matches(['<', '>']).trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty());
    if p.subparts.is_empty() && p.ctype.mimetype.starts_with("image/") {
        if let Some(c) = &cid {
            if inline.len() < 200 {
                inline.insert(c.clone(), Arc::new(p.get_body_raw().unwrap_or_default()));
            }
            // ohne Dateinamen ist es reiner HTML-Schmuck und kein Anhang
            if filename.is_none() && !matches!(disp.disposition, DispositionType::Attachment) {
                return;
            }
        }
    }
    let mut push = |a: Attachment| att.push((a, cid.clone()));
    if matches!(disp.disposition, DispositionType::Attachment) {
        push(attachment(p, filename));
        return;
    }
    if !p.subparts.is_empty() {
        for s in &p.subparts {
            walk(s, plain, html, att, inline, depth + 1);
        }
        return;
    }
    match p.ctype.mimetype.as_str() {
        // benannte Textdateien nach dem eigentlichen Text sind Anhänge (z. B. log.txt)
        "text/plain" | "text/html" if filename.is_some() && (plain.is_some() || html.is_some()) => {
            push(attachment(p, filename));
        }
        "text/plain" => {
            if plain.is_none() {
                *plain = p.get_body().ok();
            }
        }
        "text/html" => {
            if html.is_none() {
                *html = p.get_body().ok();
            }
        }
        _ => {
            if filename.is_some() {
                push(attachment(p, filename));
            }
        }
    }
}

/// Entfernt Steuerzeichen (auch ESC-Sequenzen aus bösartigen Mails), Tabs → Leerzeichen.
pub fn sanitize(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => o.push('\n'),
            '\t' => o.push_str("    "),
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o
}

/// Einzeilig: Steuerzeichen/Zeilenumbrüche → Leerzeichen, Mehrfach-Leerzeichen zusammenfassen.
pub fn clean_line(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            if !space && !o.is_empty() {
                o.push(' ');
            }
            space = true;
        } else {
            o.push(c);
            space = false;
        }
    }
    o.trim_end().to_string()
}

/// Einfache, robuste HTML→Text-Umwandlung (ohne externe Abhängigkeit).
pub fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase(); // gleiche Byte-Positionen wie `html`
    let b = html.as_bytes();
    let mut out = String::with_capacity(html.len() / 2);
    let mut i = 0;
    while i < html.len() {
        if b[i] == b'<' {
            let Some(rel) = html[i..].find('>') else { break };
            let end = i + rel;
            let tag = &lower[i + 1..end];
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !closing && matches!(name.as_str(), "script" | "style" | "head" | "title") {
                let close = format!("</{name}");
                match lower[end..].find(&close) {
                    Some(p) => {
                        i = end + p; // schließendes Tag wird normal verarbeitet
                        continue;
                    }
                    None => break,
                }
            }
            match name.as_str() {
                "br" | "p" | "div" | "tr" | "table" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                | "ul" | "ol" | "hr" => out.push('\n'),
                "li" if !closing => out.push_str("\n • "),
                "td" | "th" if closing => out.push_str("  "),
                _ => {}
            }
            i = end + 1;
        } else {
            let next = html[i..].find('<').map(|p| i + p).unwrap_or(html.len());
            out.push_str(&decode_entities(&collapse_ws(&html[i..next])));
            i = next;
        }
    }
    // Zeilen trimmen, mehr als eine Leerzeile zusammenfassen
    let mut res = String::with_capacity(out.len());
    let mut blank = 0;
    for line in out.lines() {
        let t = line.trim();
        if t.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        res.push_str(t);
        res.push('\n');
    }
    res.trim().to_string()
}

fn collapse_ws(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut sp = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !sp {
                o.push(' ');
            }
            sp = true;
        } else {
            o.push(c);
            sp = false;
        }
    }
    o
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        o.push_str(&rest[..p]);
        let after = &rest[p + 1..];
        let end = after.find(';').filter(|&e| e <= 10);
        let decoded = end.and_then(|e| {
            let ent = &after[..e];
            let c = match ent {
                "nbsp" => Some(' '),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "auml" => Some('ä'),
                "ouml" => Some('ö'),
                "uuml" => Some('ü'),
                "Auml" => Some('Ä'),
                "Ouml" => Some('Ö'),
                "Uuml" => Some('Ü'),
                "szlig" => Some('ß'),
                "euro" => Some('€'),
                "copy" => Some('©'),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "hellip" => Some('…'),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                o.push(c);
                rest = &after[e + 1..];
            }
            None => {
                o.push('&');
                rest = after;
            }
        }
    }
    o.push_str(rest);
    o
}

/// Dekodiert IMAP-Ordnernamen (modified UTF-7, RFC 3501), z. B. "Entw&APw-rfe" → "Entwürfe".
pub fn decode_utf7(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(j) = after.find('-') else { return s.to_string() };
        let enc = &after[..j];
        if enc.is_empty() {
            out.push('&');
        } else {
            let mut bits: u32 = 0;
            let mut nbits = 0;
            let mut units: Vec<u16> = vec![];
            for c in enc.bytes() {
                let v = match c {
                    b'A'..=b'Z' => c - b'A',
                    b'a'..=b'z' => c - b'a' + 26,
                    b'0'..=b'9' => c - b'0' + 52,
                    b'+' => 62,
                    b',' => 63,
                    _ => return s.to_string(),
                } as u32;
                bits = (bits << 6) | v;
                nbits += 6;
                if nbits >= 16 {
                    nbits -= 16;
                    units.push((bits >> nbits) as u16);
                    bits &= (1 << nbits) - 1;
                }
            }
            out.push_str(&String::from_utf16_lossy(&units));
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

/// Ordnername für IMAP (modifiziertes UTF-7, RFC 3501): "Entwürfe" → "Entw&APw-rfe"
pub fn encode_utf7(s: &str) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let mut out = String::with_capacity(s.len());
    let mut run: Vec<u16> = vec![];
    let flush = |run: &mut Vec<u16>, out: &mut String| {
        if run.is_empty() {
            return;
        }
        out.push('&');
        let bytes: Vec<u8> = run.iter().flat_map(|u| u.to_be_bytes()).collect();
        for chunk in bytes.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
            for i in 0..=chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out.push('-');
        run.clear();
    };
    for c in s.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut run, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            run.extend(c.encode_utf16(&mut [0; 2]).iter());
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf7_encode_roundtrip() {
        assert_eq!(encode_utf7("Entwürfe"), "Entw&APw-rfe");
        assert_eq!(encode_utf7("A&B"), "A&-B");
        for n in ["Rechnungen 2026", "Grüße/Übersicht", "日本語", "a😀b", "Straße & Co"] {
            assert_eq!(decode_utf7(&encode_utf7(n)), n);
        }
    }

    #[test]
    fn utf7() {
        assert_eq!(decode_utf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_utf7("A&-B"), "A&B");
        assert_eq!(decode_utf7("INBOX"), "INBOX");
    }

    #[test]
    fn html() {
        let t = html_to_text("<html><head><style>x{}</style></head><body><p>Hallo&nbsp;Welt</p><br>Gr&uuml;&szlig;e &amp; mehr</body></html>");
        assert_eq!(t, "Hallo Welt\n\nGrüße & mehr");
    }

    #[test]
    fn parse_simple() {
        let raw = b"From: =?utf-8?q?J=C3=BCrgen?= <j@example.com>\r\nTo: a@b.de, \"X, Y\" <x@y.de>\r\nSubject: Test\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHallo\x1b[31m rot\r\n";
        let m = parse(raw);
        assert_eq!(m.from[0].short(), "Jürgen");
        assert_eq!(m.to.len(), 2);
        assert_eq!(m.to[1].quoted(), "\"X, Y\" <x@y.de>");
        assert_eq!(m.body.trim(), "Hallo[31m rot");
    }

    #[test]
    fn attachments() {
        let raw = b"From: a@b.de\r\nSubject: x\r\nContent-Type: multipart/mixed; boundary=XX\r\n\r\n--XX\r\nContent-Type: text/plain\r\n\r\nText\r\n--XX\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"r.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGFsbG8=\r\n--XX--\r\n";
        let m = parse(raw);
        assert_eq!(m.body.trim(), "Text");
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].name, "r.pdf");
        assert_eq!(m.attachments[0].data, b"Hallo");
        assert!(summary(raw).attachment);
    }

    #[test]
    fn garbage_does_not_panic() {
        let _ = parse(b"\xff\xfe\x00garbage<<<>>>");
        let _ = summary(b"\x00\x01");
        let a = Attachment { name: "../../etc/passwd".into(), mime: String::new(), data: vec![] };
        assert_eq!(a.safe_name(), "passwd");
        let _ = html_to_text("<a <b &#99999999; &x");
    }
}
