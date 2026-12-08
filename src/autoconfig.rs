//! Servereinstellungen aus der Mailadresse ermitteln – wie Thunderbird:
//! 1. Konfigurationsdatei des Anbieters (autoconfig.<domain>, /.well-known/autoconfig)
//! 2. Mozilla-Anbieterdatenbank (ISPDB, es wird nur die Domain gesendet)
//! 3. DNS-SRV-Einträge (RFC 6186: _imaps._tcp, _submissions._tcp, _submission._tcp)
//! 4. MX-Eintrag → Hoster (z. B. mx00.ionos.de → ionos.de) und dafür 1./2.
//! 5. Übliche Servernamen ausprobieren (imap./mail./smtp.<domain>, MX-Host)

use anyhow::{bail, Result};
use std::{
    net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket},
    time::Duration,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// SMTP mit STARTTLS (sonst TLS ab Verbindungsbeginn)
    pub smtp_starttls: bool,
    /// Benutzername, falls nicht die komplette Adresse
    pub user: Option<String>,
    /// Woher die Angaben stammen (für die Anzeige)
    pub source: String,
}

pub fn discover(email: &str) -> Result<Found> {
    let email = email.trim();
    let Some((_, domain)) = email.rsplit_once('@') else { bail!("Keine gültige Adresse") };
    let domain = domain.trim().trim_end_matches('.').to_lowercase();
    if !domain.contains('.') || domain.chars().any(|c| !(c.is_ascii_alphanumeric() || c == '.' || c == '-')) {
        bail!("Keine gültige Domain");
    }
    let agent = agent();
    if let Some(f) = from_http(&agent, email, &domain) {
        return Ok(f);
    }
    if let Some(f) = from_srv(&domain) {
        return Ok(f);
    }
    let mx = dns(&domain, 15).unwrap_or_default();
    if let Some(mx_host) = mx.first().map(|r| r.target.clone()) {
        let base = base_domain(&mx_host);
        if base != domain {
            if let Some(mut f) = from_http(&agent, email, &base) {
                f.source = format!("{} (Hoster {base} laut MX-Eintrag)", f.source);
                return Ok(f);
            }
        }
    }
    if let Some(f) = probe(&domain, mx.first().map(|r| r.target.as_str())) {
        return Ok(f);
    }
    bail!("Keine Servereinstellungen für {domain} gefunden – bitte unter „Server“ von Hand eintragen")
}

fn agent() -> ureq::Agent {
    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .max_redirects(3)
        .user_agent("rivet")
        .build();
    ureq::Agent::new_with_config(cfg)
}

fn from_http(agent: &ureq::Agent, email: &str, domain: &str) -> Option<Found> {
    let enc: String = email
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    let urls = [
        (format!("https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={enc}"), format!("autoconfig.{domain}")),
        (format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"), domain.to_string()),
        // nur die Domain, nie die Adresse
        (format!("https://autoconfig.thunderbird.net/v1.1/{domain}"), "Thunderbird-Anbieterdatenbank".to_string()),
    ];
    for (url, src) in urls {
        let Ok(mut r) = agent.get(&url).call() else { continue };
        let Ok(body) = r.body_mut().with_config().limit(256 * 1024).read_to_string() else { continue };
        if let Some(mut f) = parse_xml(&body, email) {
            f.source = src;
            return Some(f);
        }
    }
    None
}

/// Liest das Thunderbird-Autoconfig-Format (clientConfig 1.1)
pub fn parse_xml(xml: &str, email: &str) -> Option<Found> {
    let (local, domain) = email.rsplit_once('@').unwrap_or((email, ""));
    let fill = |s: &str| s.replace("%EMAILADDRESS%", email).replace("%EMAILLOCALPART%", local).replace("%EMAILDOMAIN%", domain);
    let blocks = |open: &str, close: &str| -> Vec<(String, u16, String, String)> {
        let mut out = vec![];
        let mut rest = xml;
        while let Some(i) = rest.find(open) {
            let after = &rest[i..];
            let Some(head_end) = after.find('>') else { break };
            let head = &after[..head_end];
            let Some(end) = after.find(close) else { break };
            let body = &after[..end];
            rest = &after[end..];
            let typ = attr(head, "type").unwrap_or_default().to_lowercase();
            let host = fill(&tag(body, "hostname").unwrap_or_default());
            let port = tag(body, "port").and_then(|p| p.trim().parse().ok()).unwrap_or(0);
            let sock = tag(body, "socketType").unwrap_or_default().to_uppercase();
            let user = fill(&tag(body, "username").unwrap_or_default());
            if valid_host(&host) && port > 0 {
                out.push((typ, port, sock, format!("{host}\n{user}")));
            }
        }
        out
    };
    let split = |s: &str| {
        let (h, u) = s.split_once('\n').unwrap_or((s, ""));
        (h.to_string(), u.to_string())
    };
    let inc = blocks("<incomingServer", "</incomingServer>");
    let imap: Vec<_> = inc.iter().filter(|b| b.0 == "imap").collect();
    // Rivet spricht IMAP über TLS; nur-STARTTLS-Angaben: gleicher Server, Port 993
    let (ih, iu, ip) = match imap.iter().find(|b| b.2 == "SSL") {
        Some(b) => {
            let (h, u) = split(&b.3);
            (h, u, b.1)
        }
        None => {
            let b = imap.first()?;
            let (h, u) = split(&b.3);
            (h, u, 993)
        }
    };
    let out = blocks("<outgoingServer", "</outgoingServer>");
    let smtp: Vec<_> = out.iter().filter(|b| b.0 == "smtp").collect();
    let s = smtp.iter().find(|b| b.2 == "SSL").or_else(|| smtp.iter().find(|b| b.2 == "STARTTLS")).or(smtp.first())?;
    let (sh, _) = split(&s.3);
    let user = Some(iu).filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case(email));
    Some(Found { imap_host: ih, imap_port: ip, smtp_host: sh, smtp_port: s.1, smtp_starttls: s.2 == "STARTTLS", user, source: String::new() })
}

fn tag(s: &str, name: &str) -> Option<String> {
    let a = s.find(&format!("<{name}>"))? + name.len() + 2;
    let b = s[a..].find(&format!("</{name}>"))? + a;
    Some(s[a..b].trim().to_string())
}

fn attr(head: &str, name: &str) -> Option<String> {
    let i = head.find(&format!("{name}="))? + name.len() + 1;
    let q = head[i..].chars().next()?;
    let rest = &head[i + 1..];
    Some(rest[..rest.find(q)?].to_string())
}

fn valid_host(h: &str) -> bool {
    !h.is_empty() && h.len() < 254 && h.contains('.') && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

fn from_srv(domain: &str) -> Option<Found> {
    let pick = |name: String| dns(&name, 33).ok().and_then(|mut v| {
        v.retain(|r| r.target != "." && !r.target.is_empty() && r.port > 0);
        v.sort_by_key(|r| r.pref);
        v.into_iter().next()
    });
    let imap = pick(format!("_imaps._tcp.{domain}"))?;
    let (smtp, starttls) = match pick(format!("_submissions._tcp.{domain}")) {
        Some(s) => (s, false),
        None => (pick(format!("_submission._tcp.{domain}"))?, true),
    };
    Some(Found {
        imap_host: imap.target,
        imap_port: imap.port,
        smtp_host: smtp.target,
        smtp_port: smtp.port,
        smtp_starttls: starttls,
        user: None,
        source: "DNS-SRV-Einträge".into(),
    })
}

/// mx00.ionos.de → ionos.de; mail.example.co.uk → example.co.uk
fn base_domain(host: &str) -> String {
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    let n = labels.len();
    if n <= 2 {
        return labels.join(".");
    }
    let take = if labels[n - 1].len() == 2 && labels[n - 2].len() <= 3 && matches!(labels[n - 2], "co" | "com" | "net" | "org" | "ac" | "gv" | "or") { 3 } else { 2 };
    labels[n - take.min(n)..].join(".")
}

fn probe(domain: &str, mx: Option<&str>) -> Option<Found> {
    let mut hosts: Vec<String> = vec![format!("imap.{domain}"), format!("mail.{domain}"), domain.to_string()];
    let mut shosts: Vec<String> = vec![format!("smtp.{domain}"), format!("mail.{domain}"), domain.to_string()];
    if let Some(m) = mx {
        hosts.push(m.to_string());
        shosts.push(m.to_string());
    }
    let imap = hosts.into_iter().find(|h| open(h, 993))?;
    let (smtp, port) = shosts.iter().flat_map(|h| [(h, 465u16), (h, 587)]).find(|(h, p)| open(h, *p))?;
    Some(Found {
        imap_host: imap,
        imap_port: 993,
        smtp_host: smtp.clone(),
        smtp_port: port,
        smtp_starttls: port == 587,
        user: None,
        source: "übliche Servernamen (ausprobiert)".into(),
    })
}

fn open(host: &str, port: u16) -> bool {
    let Ok(addrs) = (host, port).to_socket_addrs() else { return false };
    addrs.take(2).any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok())
}

// ---------- minimaler DNS-Client für MX- und SRV-Abfragen ----------

#[derive(Debug, Default)]
struct Rec {
    pref: u16,
    port: u16,
    target: String,
}

fn nameserver() -> SocketAddr {
    std::fs::read_to_string("/etc/resolv.conf")
        .ok()
        .and_then(|s| {
            s.lines()
                .filter_map(|l| l.trim().strip_prefix("nameserver"))
                .filter_map(|a| a.trim().parse::<std::net::IpAddr>().ok())
                .next()
        })
        .map(|ip| SocketAddr::new(ip, 53))
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 53], 53)))
}

fn dns(name: &str, qtype: u16) -> Result<Vec<Rec>> {
    let id = (std::process::id() as u16) ^ (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.subsec_nanos() as u16);
    let mut q = vec![];
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for l in name.trim_end_matches('.').split('.') {
        if l.is_empty() || l.len() > 63 {
            bail!("ungültiger Name");
        }
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&[0, 1]);
    let ns = nameserver();
    let sock = UdpSocket::bind(if ns.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = [0u8; 4096];
    for _ in 0..2 {
        sock.send_to(&q, ns)?;
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        if from != ns || n < 12 || buf[..2] != id.to_be_bytes() {
            continue;
        }
        return parse_answer(&buf[..n], qtype);
    }
    bail!("DNS-Zeitüberschreitung")
}

fn parse_answer(m: &[u8], qtype: u16) -> Result<Vec<Rec>> {
    let u16at = |i: usize| -> Result<u16> { Ok(u16::from_be_bytes([*m.get(i).ok_or_else(|| anyhow::anyhow!("kurz"))?, *m.get(i + 1).ok_or_else(|| anyhow::anyhow!("kurz"))?])) };
    let qd = u16at(4)? as usize;
    let an = u16at(6)? as usize;
    let mut i = 12;
    for _ in 0..qd {
        i = read_name(m, i)?.1 + 4;
    }
    let mut out = vec![];
    for _ in 0..an {
        i = read_name(m, i)?.1;
        let typ = u16at(i)?;
        let len = u16at(i + 8)? as usize;
        let rd = i + 10;
        if rd + len > m.len() {
            bail!("kaputte Antwort");
        }
        if typ == qtype {
            match qtype {
                15 => out.push(Rec { pref: u16at(rd)?, port: 0, target: read_name(m, rd + 2)?.0 }),
                33 => out.push(Rec { pref: u16at(rd)?, port: u16at(rd + 4)?, target: read_name(m, rd + 6)?.0 }),
                _ => {}
            }
        }
        i = rd + len;
    }
    out.sort_by_key(|r| r.pref);
    Ok(out)
}

/// Name an Position `i` lesen (mit Kompression); gibt Name und Position nach dem Namen zurück
fn read_name(m: &[u8], mut i: usize) -> Result<(String, usize)> {
    let mut labels: Vec<String> = vec![];
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *m.get(i).ok_or_else(|| anyhow::anyhow!("kurz"))? as usize;
        if len == 0 {
            i += 1;
            break;
        }
        if len & 0xc0 == 0xc0 {
            let p = ((len & 0x3f) << 8) | *m.get(i + 1).ok_or_else(|| anyhow::anyhow!("kurz"))? as usize;
            end.get_or_insert(i + 2);
            jumps += 1;
            if jumps > 20 {
                bail!("Schleife");
            }
            i = p;
            continue;
        }
        let l = m.get(i + 1..i + 1 + len).ok_or_else(|| anyhow::anyhow!("kurz"))?;
        labels.push(String::from_utf8_lossy(l).to_lowercase());
        i += 1 + len;
    }
    Ok((labels.join("."), end.unwrap_or(i)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml() {
        let x = r#"<?xml version="1.0"?><clientConfig version="1.1"><emailProvider id="x.de">
          <incomingServer type="pop3"><hostname>pop.x.de</hostname><port>995</port><socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer>
          <incomingServer type="imap"><hostname>imap.x.de</hostname><port>143</port><socketType>STARTTLS</socketType><username>%EMAILLOCALPART%</username></incomingServer>
          <incomingServer type="imap"><hostname>imap.x.de</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILLOCALPART%</username></incomingServer>
          <outgoingServer type="smtp"><hostname>mail.x.de</hostname><port>587</port><socketType>STARTTLS</socketType></outgoingServer>
        </emailProvider></clientConfig>"#;
        let f = parse_xml(x, "max@x.de").unwrap();
        assert_eq!((f.imap_host.as_str(), f.imap_port), ("imap.x.de", 993));
        assert_eq!((f.smtp_host.as_str(), f.smtp_port, f.smtp_starttls), ("mail.x.de", 587, true));
        assert_eq!(f.user.as_deref(), Some("max"));
        assert!(parse_xml("<html>404</html>", "a@b.de").is_none());
    }

    #[test]
    fn base() {
        assert_eq!(base_domain("mx00.ionos.de."), "ionos.de");
        assert_eq!(base_domain("mx.example.co.uk"), "example.co.uk");
        assert_eq!(base_domain("x.de"), "x.de");
    }

    #[test]
    fn dns_answer() {
        // Antwort auf MX x.de: mx.x.de (Kompression auf den Fragenamen)
        let mut m = vec![0, 1, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        m.extend_from_slice(&[1, b'x', 2, b'd', b'e', 0, 0, 15, 0, 1]);
        m.extend_from_slice(&[0xc0, 12, 0, 15, 0, 1, 0, 0, 0, 60, 0, 7, 0, 10, 2, b'm', b'x', 0xc0, 12]);
        let r = parse_answer(&m, 15).unwrap();
        assert_eq!((r[0].pref, r[0].target.as_str()), (10, "mx.x.de"));
        assert!(parse_answer(&m[..20], 15).is_err());
    }
}

#[cfg(test)]
mod live {
    /// `RIVET_AUTOCONFIG=a@x.de,b@y.de cargo test live -- --ignored --nocapture`
    #[test]
    #[ignore]
    #[allow(deprecated)]
    fn live() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        println!("MX gmx.de: {:?}", super::dns("gmx.de", 15).map(|v| v.into_iter().map(|r| r.target).collect::<Vec<_>>()));
        println!("SRV fastmail: {:?}", super::from_srv("fastmail.com"));
        for e in std::env::var("RIVET_AUTOCONFIG").unwrap_or_default().split(',').filter(|e| !e.is_empty()) {
            let t = std::time::Instant::now();
            println!("{e}: {:?} ({} ms)", super::discover(e), t.elapsed().as_millis());
        }
    }
}
