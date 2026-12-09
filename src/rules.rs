//! Selbst angelegte Regeln: eingehende Mails sortieren, markieren, löschen oder automatisch beantworten.
//! Regeln: ~/.config/rivet/rules.toml – Stand (zuletzt geprüfte Mail, wem schon geantwortet wurde):
//! ~/.config/rivet/rules-state.toml

use crate::backend::Header;
use crate::config::{self, write_private};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Höchstens eine automatische Antwort je Absender und Regel in diesem Zeitraum
pub const REPLY_INTERVAL_SECS: i64 = 4 * 24 * 3600;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    From,
    To,
    Subject,
    Any,
    /// Mailtext (sucht der Server, nur „enthält“ / „enthält nicht“)
    Body,
}

impl Field {
    pub const ALL: [Field; 5] = [Field::From, Field::To, Field::Subject, Field::Any, Field::Body];
    pub fn label(self) -> &'static str {
        match self {
            Field::From => "Von",
            Field::To => "An/Cc",
            Field::Subject => "Betreff",
            Field::Any => "Von, An oder Betreff",
            Field::Body => "Mailtext",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Contains,
    NotContains,
    Is,
    StartsWith,
    EndsWith,
}

impl Op {
    pub const ALL: [Op; 5] = [Op::Contains, Op::NotContains, Op::Is, Op::StartsWith, Op::EndsWith];
    pub fn label(self) -> &'static str {
        match self {
            Op::Contains => "enthält",
            Op::NotContains => "enthält nicht",
            Op::Is => "ist genau",
            Op::StartsWith => "beginnt mit",
            Op::EndsWith => "endet mit",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Cond {
    pub field: Field,
    pub op: Op,
    pub value: String,
}

impl Default for Cond {
    fn default() -> Self {
        Cond { field: Field::From, op: Op::Contains, value: String::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    pub enabled: bool,
    /// Nur für dieses Konto (Adresse); leer = alle Konten
    pub account: String,
    /// true: alle Bedingungen müssen zutreffen; false: eine genügt
    pub match_all: bool,
    pub conds: Vec<Cond>,
    /// In diesen Ordner verschieben (IMAP-Name)
    pub move_to: String,
    pub mark_read: bool,
    pub flag: bool,
    pub delete: bool,
    /// Automatisch antworten (mit `reply` als Text)
    pub auto_reply: bool,
    pub reply: String,
    /// Betreff der Antwort; leer = „Re: <Betreff>“
    pub reply_subject: String,
    /// Danach keine weiteren Regeln anwenden
    pub stop: bool,
}

impl Rule {
    pub fn new() -> Self {
        Rule { name: "Neue Regel".into(), enabled: true, match_all: true, conds: vec![Cond::default()], ..Default::default() }
    }

    pub fn applies_to(&self, account_email: &str) -> bool {
        self.account.trim().is_empty() || self.account.trim().eq_ignore_ascii_case(account_email.trim())
    }

    pub fn matches(&self, h: &Header) -> bool {
        let conds: Vec<&Cond> = self.conds.iter().filter(|c| !c.value.trim().is_empty()).collect();
        if conds.is_empty() {
            return false; // eine Regel ohne Bedingung würde jede Mail treffen – lieber nichts tun
        }
        let one = |c: &&Cond| cond_matches(c, h);
        if self.match_all {
            conds.iter().all(one)
        } else {
            conds.iter().any(one)
        }
    }

    pub fn replies(&self) -> bool {
        self.auto_reply && !self.reply.trim().is_empty()
    }

    pub fn has_action(&self) -> bool {
        !self.move_to.trim().is_empty() || self.mark_read || self.flag || self.delete || self.replies()
    }

    /// Kurzbeschreibung für die Liste
    pub fn summary(&self) -> String {
        let mut a = vec![];
        if !self.move_to.trim().is_empty() {
            a.push(format!("→ {}", crate::mime::decode_utf7(&self.move_to)));
        }
        if self.mark_read {
            a.push("gelesen".into());
        }
        if self.flag {
            a.push("Stern".into());
        }
        if self.delete {
            a.push("löschen".into());
        }
        if self.replies() {
            a.push("automatische Antwort".into());
        }
        if a.is_empty() {
            "keine Aktion".into()
        } else {
            a.join(" · ")
        }
    }
}

/// Alle Begriffe, nach denen der Server im Mailtext suchen soll
pub fn body_terms(rules: &[Rule]) -> Vec<String> {
    let mut v: Vec<String> = rules
        .iter()
        .filter(|r| r.enabled)
        .flat_map(|r| r.conds.iter())
        .filter(|c| c.field == Field::Body && !c.value.trim().is_empty())
        .map(|c| c.value.trim().to_lowercase())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Vorlage: Newsletter am Abmelde-Link im Text erkennen und einsortieren
pub fn newsletter_rule(move_to: String) -> Rule {
    let c = |v: &str| Cond { field: Field::Body, op: Op::Contains, value: v.into() };
    Rule { name: "Newsletter einsortieren".into(), match_all: false, conds: vec![c("unsubscribe"), c("abmelden")], move_to, ..Rule::new() }
}

fn cond_matches(c: &Cond, h: &Header) -> bool {
    let v = c.value.trim().to_lowercase();
    if c.field == Field::Body {
        let hit = h.body_hits.contains(&v);
        return if c.op == Op::NotContains { !hit } else { hit };
    }
    let texts: Vec<String> = match c.field {
        Field::From => vec![format!("{} <{}>", h.from, h.from_email).to_lowercase(), h.from_email.to_lowercase()],
        Field::To => vec![h.to.to_lowercase()],
        Field::Subject => vec![h.subject.to_lowercase()],
        Field::Body => vec![], // oben behandelt
        Field::Any => vec![
            format!("{} <{}>", h.from, h.from_email).to_lowercase(),
            h.from_email.to_lowercase(),
            h.to.to_lowercase(),
            h.subject.to_lowercase(),
        ],
    };
    let hit = |t: &String| match c.op {
        Op::Contains | Op::NotContains => t.contains(&v),
        Op::Is => t.trim() == v,
        Op::StartsWith => t.trim_start().starts_with(&v),
        Op::EndsWith => t.trim_end().ends_with(&v),
    };
    match c.op {
        Op::NotContains => !texts.iter().any(hit),
        // „An“ enthält mehrere Adressen: „ist/beginnt/endet“ prüft jede einzeln
        _ if c.field == Field::To || c.field == Field::Any => {
            texts.iter().any(hit) || h.to.to_lowercase().split(',').map(|s| s.trim().to_string()).any(|t| hit(&t) || hit(&addr_of(&t)))
        }
        _ => texts.iter().any(hit),
    }
}

fn addr_of(s: &str) -> String {
    match (s.rfind('<'), s.rfind('>')) {
        (Some(a), Some(b)) if a < b => s[a + 1..b].to_string(),
        _ => s.to_string(),
    }
}

/// Was die Regeln mit einer Mail tun sollen
#[derive(Default, Debug, PartialEq)]
pub struct Outcome {
    pub move_to: Option<String>,
    pub mark_read: bool,
    pub flag: bool,
    pub delete: bool,
    /// (Regel-Index, Betreff, Text)
    pub replies: Vec<(usize, String, String)>,
}

pub fn evaluate(rules: &[Rule], account_email: &str, h: &Header) -> Outcome {
    let mut o = Outcome::default();
    for (i, r) in rules.iter().enumerate() {
        if !r.enabled || !r.applies_to(account_email) || !r.matches(h) {
            continue;
        }
        if !r.move_to.trim().is_empty() && o.move_to.is_none() {
            o.move_to = Some(r.move_to.trim().to_string());
        }
        o.mark_read |= r.mark_read;
        o.flag |= r.flag;
        o.delete |= r.delete;
        if r.replies() {
            let subject = if r.reply_subject.trim().is_empty() { reply_subject(&h.subject) } else { r.reply_subject.trim().to_string() };
            o.replies.push((i, subject, r.reply.clone()));
        }
        if r.stop {
            break;
        }
    }
    o
}

fn reply_subject(s: &str) -> String {
    let l = s.to_lowercase();
    if l.starts_with("re:") || l.starts_with("aw:") {
        s.to_string()
    } else {
        format!("Re: {s}")
    }
}

/// Darf auf diese Mail automatisch geantwortet werden? Gibt die Zieladresse zurück.
pub fn reply_target(h: &Header, own: &[String]) -> Option<String> {
    if h.automated {
        return None;
    }
    let to = if h.reply_to.trim().is_empty() { h.from_email.trim() } else { h.reply_to.trim() }.to_lowercase();
    if !to.contains('@') || own.iter().any(|o| o.trim().eq_ignore_ascii_case(&to) || o.trim().eq_ignore_ascii_case(&h.from_email)) {
        return None;
    }
    let local = to.split('@').next().unwrap_or("");
    let blocked = ["noreply", "no-reply", "no_reply", "donotreply", "do-not-reply", "mailer-daemon", "postmaster", "bounce", "notification", "notifications"];
    if blocked.iter().any(|b| local.contains(b)) || local.starts_with("owner-") || local.ends_with("-request") {
        return None;
    }
    Some(to)
}

// ---------- Laden/Speichern ----------

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default, rename = "rule")]
    rules: Vec<Rule>,
}

fn path() -> std::path::PathBuf {
    config::dir().join("rules.toml")
}

fn state_path() -> std::path::PathBuf {
    config::dir().join("rules-state.toml")
}

pub fn load() -> Result<Vec<Rule>> {
    let p = path();
    match std::fs::read_to_string(&p) {
        Ok(s) => Ok(toml::from_str::<File>(&s).with_context(|| format!("Fehler in {}", p.display()))?.rules),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e).with_context(|| format!("{} nicht lesbar", p.display())),
    }
}

pub fn save(rules: &[Rule]) -> Result<()> {
    let s = toml::to_string_pretty(&File { rules: rules.to_vec() })?;
    write_private(&path(), &format!("# Rivet – Regeln\n{s}"))
}

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct State {
    /// Konto-Adresse → höchste bereits geprüfte UID im Posteingang
    #[serde(default)]
    pub last_uid: BTreeMap<String, u32>,
    /// "Regelname|Absender" → Zeitpunkt der letzten automatischen Antwort
    #[serde(default)]
    pub replied: BTreeMap<String, i64>,
}

impl State {
    pub fn load() -> State {
        std::fs::read_to_string(state_path()).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&mut self, now: i64) {
        self.replied.retain(|_, t| now - *t < REPLY_INTERVAL_SECS);
        if let Ok(s) = toml::to_string_pretty(self) {
            let _ = write_private(&state_path(), &s);
        }
    }

    /// Neue (noch nicht geprüfte) Mails eines Kontos; beim allerersten Mal werden
    /// vorhandene Mails nur vorgemerkt, nicht bearbeitet.
    pub fn take_new<'a>(&mut self, account: &str, items: &'a [Header]) -> Vec<&'a Header> {
        let Some(max) = items.iter().map(|h| h.uid).max() else { return vec![] };
        let key = account.to_lowercase();
        let out = match self.last_uid.get(&key) {
            None => vec![],
            // UIDs neu vergeben (UIDVALIDITY): nichts nachholen
            Some(&last) if max < last => vec![],
            Some(&last) => {
                let mut v: Vec<&Header> = items.iter().filter(|h| h.uid > last).collect();
                v.sort_by_key(|h| h.uid);
                v
            }
        };
        let e = self.last_uid.entry(key).or_insert(0);
        *e = (*e).max(max);
        if max < *e && out.is_empty() {
            *e = max;
        }
        out
    }

    pub fn may_reply(&self, rule: &str, to: &str, now: i64) -> bool {
        self.replied.get(&format!("{rule}|{to}")).is_none_or(|t| now - t >= REPLY_INTERVAL_SECS)
    }

    pub fn note_reply(&mut self, rule: &str, to: &str, now: i64) {
        self.replied.insert(format!("{rule}|{to}"), now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(uid: u32, from: &str, email: &str, to: &str, subject: &str) -> Header {
        Header {
            acc: 0,
            uid,
            seen: false,
            flagged: false,
            attachment: false,
            from: from.into(),
            from_email: email.into(),
            subject: subject.into(),
            date: String::new(),
            ts: 0,
            to: to.into(),
            reply_to: String::new(),
            message_id: "<m@x>".into(),
            references: String::new(),
            automated: false,
            body_hits: vec![],
        }
    }

    #[test]
    fn matching() {
        let m = h(1, "GitHub", "noreply@github.com", "Eva <eva@x.de>, team@x.de", "[rivet] CI: build failed");
        let mut r = Rule::new();
        r.conds = vec![Cond { field: Field::From, op: Op::EndsWith, value: "@GitHub.com".into() }];
        r.move_to = "Projekte/CI".into();
        assert!(r.matches(&m));
        r.conds.push(Cond { field: Field::Subject, op: Op::Contains, value: "succeeded".into() });
        assert!(!r.matches(&m));
        r.match_all = false;
        assert!(r.matches(&m));
        let to = Rule { conds: vec![Cond { field: Field::To, op: Op::Is, value: "team@x.de".into() }], ..Rule::new() };
        assert!(to.matches(&m));
        let not = Rule { conds: vec![Cond { field: Field::Subject, op: Op::NotContains, value: "failed".into() }], ..Rule::new() };
        assert!(!not.matches(&m));
        // leere Bedingungen treffen nie
        assert!(!Rule::new().matches(&m));
    }

    #[test]
    fn evaluate_and_stop() {
        let m = h(1, "Lena", "lena@firma.de", "eva@x.de", "Urlaub");
        let a = Rule {
            conds: vec![Cond { field: Field::From, op: Op::EndsWith, value: "firma.de".into() }],
            move_to: "Firma".into(),
            auto_reply: true,
            reply: "Bin im Urlaub".into(),
            stop: true,
            ..Rule::new()
        };
        let b = Rule { conds: vec![Cond { field: Field::Any, op: Op::Contains, value: "urlaub".into() }], delete: true, ..Rule::new() };
        let o = evaluate(&[a.clone(), b.clone()], "eva@x.de", &m);
        assert_eq!(o.move_to.as_deref(), Some("Firma"));
        assert!(!o.delete);
        assert_eq!(o.replies, vec![(0, "Re: Urlaub".to_string(), "Bin im Urlaub".to_string())]);
        let other_acc = Rule { account: "andere@y.de".into(), ..a };
        assert!(evaluate(&[other_acc, b], "eva@x.de", &m).delete);
    }

    #[test]
    fn reply_safety() {
        let own = vec!["eva@x.de".to_string()];
        assert_eq!(reply_target(&h(1, "Lena", "lena@firma.de", "", ""), &own).as_deref(), Some("lena@firma.de"));
        assert!(reply_target(&h(1, "GitHub", "noreply@github.com", "", ""), &own).is_none());
        assert!(reply_target(&h(1, "Ich", "eva@x.de", "", ""), &own).is_none());
        assert!(reply_target(&h(1, "Daemon", "MAILER-DAEMON@x.de", "", ""), &own).is_none());
        let mut list = h(1, "Liste", "liste@x.de", "", "");
        list.automated = true;
        assert!(reply_target(&list, &own).is_none());
        let mut s = State::default();
        assert!(s.may_reply("R", "a@b.de", 1000));
        s.note_reply("R", "a@b.de", 1000);
        assert!(!s.may_reply("R", "a@b.de", 1000 + 3600));
        assert!(s.may_reply("R", "a@b.de", 1000 + REPLY_INTERVAL_SECS));
    }

    #[test]
    fn new_mail_tracking() {
        let mut s = State::default();
        let v = vec![h(5, "", "a@b", "", ""), h(7, "", "a@b", "", "")];
        assert!(s.take_new("T@x.de", &v).is_empty()); // erstes Mal: nur vormerken
        let w = vec![h(7, "", "a@b", "", ""), h(9, "", "a@b", "", ""), h(8, "", "a@b", "", "")];
        assert_eq!(s.take_new("t@x.de", &w).iter().map(|h| h.uid).collect::<Vec<_>>(), [8, 9]);
        assert!(s.take_new("t@x.de", &w).is_empty());
        // UIDs neu vergeben
        assert!(s.take_new("t@x.de", &[h(2, "", "a@b", "", "")]).is_empty());
        assert_eq!(s.last_uid["t@x.de"], 2);
    }

    #[test]
    fn body_condition_uses_server_hits() {
        let rules = vec![newsletter_rule("Newsletter".into())];
        assert_eq!(body_terms(&rules), vec!["abmelden".to_string(), "unsubscribe".to_string()]);
        let mut news = h(1, "Shop", "news@shop.de", "t@x.de", "Angebote");
        news.body_hits = vec!["unsubscribe".into()];
        let plain = h(2, "Anna", "anna@x.de", "t@x.de", "Hallo");
        assert_eq!(evaluate(&rules, "t@x.de", &news).move_to.as_deref(), Some("Newsletter"));
        assert_eq!(evaluate(&rules, "t@x.de", &plain).move_to, None);
        let not = Rule { conds: vec![Cond { field: Field::Body, op: Op::NotContains, value: "Unsubscribe".into() }], move_to: "X".into(), ..Rule::new() };
        assert!(not.matches(&plain) && !not.matches(&news));
    }
}
