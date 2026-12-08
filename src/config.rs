use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf, process::Command};

#[derive(Deserialize, Serialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
    pub imap: Server,
    pub smtp: Server,
    /// Ohne Angabe: per IMAP SPECIAL-USE (\Sent) erkannt
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_folder: Option<String>,
    /// Ohne Angabe: per IMAP SPECIAL-USE (\Trash) erkannt
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_folder: Option<String>,
    #[serde(default = "default_limit")]
    pub fetch_limit: u32,
    #[serde(default = "default_poll")]
    pub poll_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_cmd: Option<String>,
    /// Nur SMTP: STARTTLS erzwingen (Standard: an bei Port 587)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starttls: Option<bool>,
}

fn default_limit() -> u32 {
    300
}
fn default_poll() -> u64 {
    60
}

impl Server {
    /// Liefert das Passwort (direkt oder über password_cmd), None wenn nichts konfiguriert ist.
    pub fn secret(&self) -> Result<Option<String>> {
        if let Some(p) = self.password.as_ref().filter(|p| !p.is_empty()) {
            return Ok(Some(p.clone()));
        }
        if let Some(cmd) = self.password_cmd.as_ref().filter(|c| !c.trim().is_empty()) {
            let out = Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .output()
                .with_context(|| format!("password_cmd für {} nicht ausführbar", self.host))?;
            if !out.status.success() {
                bail!(
                    "password_cmd für {} fehlgeschlagen: {}",
                    self.host,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            let s = String::from_utf8(out.stdout).context("password_cmd liefert kein UTF-8")?;
            return Ok(Some(s.lines().next().unwrap_or("").to_string()));
        }
        Ok(None)
    }
}

pub fn dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("rivet")
}

pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("RIVET_CONFIG") {
        return p.into();
    }
    dir().join("config.toml")
}

/// Mehrere Konten: `[[account]]`-Einträge. Ältere Dateien mit genau einem Konto
/// (Felder direkt auf oberster Ebene) werden weiterhin gelesen.
#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Accounts {
    #[serde(default)]
    account: Vec<Config>,
}

/// Alle Konten; leer = noch keine Konfiguration (Ersteinrichtung).
pub fn load_all() -> Result<Vec<Config>> {
    let p = path();
    let s = match fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| format!("Konfiguration {} nicht lesbar", p.display())),
    };
    parse_accounts(&s).with_context(|| format!("Fehler in {}", p.display()))
}

fn parse_accounts(s: &str) -> Result<Vec<Config>> {
    let table: toml::Table = toml::from_str(s)?;
    if table.is_empty() {
        return Ok(vec![]);
    }
    if table.contains_key("account") {
        Ok(toml::from_str::<Accounts>(s)?.account)
    } else {
        Ok(vec![toml::from_str::<Config>(s)?])
    }
}

/// Schreibt atomar (temporäre Datei + rename) mit Rechten 0600, da Passwörter enthalten sein können.
pub fn write_private(p: &PathBuf, content: &str) -> Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    {
        let mut o = fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, p)?;
    Ok(())
}

pub fn save_all(list: &[Config]) -> Result<()> {
    let s = toml::to_string_pretty(&Accounts { account: list.to_vec() })?;
    write_private(&path(), &format!("# Rivet – Konten\n{s}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_and_new_format() {
        let old = "email = \"a@x.de\"\n[imap]\nhost = \"imap.x.de\"\nuser = \"a\"\n[smtp]\nhost = \"smtp.x.de\"\nuser = \"a\"\n";
        let v = parse_accounts(old).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].email, "a@x.de");
        let mut b = v[0].clone();
        b.email = "b@y.de".into();
        let new = toml::to_string_pretty(&Accounts { account: vec![v[0].clone(), b] }).unwrap();
        let w = parse_accounts(&new).unwrap();
        assert_eq!(w.iter().map(|c| c.email.as_str()).collect::<Vec<_>>(), ["a@x.de", "b@y.de"]);
        assert!(parse_accounts("").unwrap().is_empty());
        assert!(parse_accounts("account = 5").is_err());
    }
}

// ---------- Darstellung ----------

#[derive(Deserialize, Serialize, Clone)]
#[serde(default)]
pub struct Prefs {
    pub theme: String,
    pub zoom: f32,
    pub compact: bool,
    pub notifications: bool,
    pub preview_pane: bool,
    /// Externe Bilder in HTML-Mails ohne Nachfrage laden (Standard: aus, schützt vor Tracking)
    pub remote_images: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { theme: "Rivet".into(), zoom: 1.0, compact: false, notifications: true, preview_pane: true, remote_images: false }
    }
}

pub fn load_prefs() -> Prefs {
    fs::read_to_string(dir().join("ui.toml"))
        .ok()
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_prefs(p: &Prefs) {
    if let Ok(s) = toml::to_string_pretty(p) {
        let _ = write_private(&dir().join("ui.toml"), &s);
    }
}
