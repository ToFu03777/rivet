//! Originalgetreue HTML-Darstellung mit WebKitGTK – derselben Browser-Engine wie in
//! GNOME Web, Evolution und Geary.
//!
//! WebKit läuft in einem eigenen Hilfsprozess (`rivet --render-html`): er zeichnet die Mail
//! unsichtbar und liefert ein fertiges Bild plus die Flächen aller Links. Rivet zeigt das
//! Bild an. Vorteile: kein Browserfenster, das Dialoge verdeckt; ein Absturz der Engine
//! betrifft Rivet nicht; fehlt WebKit, nutzt Rivet den eingebauten Renderer (`html.rs`).
//!
//! Die Bibliotheken werden zur Laufzeit geladen (dlopen) – zum Bauen ist kein WebKit nötig.
//!
//! Datenschutz: JavaScript aus der Mail ist abgeschaltet, Navigation wird verhindert, und
//! solange externe Inhalte nicht freigegeben sind, blockieren sie zwei unabhängige Sperren:
//! eine Content-Security-Policy im Dokument und ein ins Leere zeigender Proxy.

use base64::Engine as _;
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{BufReader, BufWriter, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Längere Mails werden abgeschnitten (Rest in der Textansicht)
const MAX_H: usize = 24_000;
const MAX_W: usize = 6_000;
/// Höhe einer Textur-Kachel (Grafikkarten haben eine Höchstgröße für Texturen)
const TILE: usize = 2048;
/// Länger darf eine einzelne Darstellung nicht dauern, sonst wird der Prozess beendet
const DEADLINE: Duration = Duration::from_secs(30);
const MAX_PAGES: usize = 10;
pub const ARG: &str = "--render-html";
/// Hilfsprozess für die eingebettete, live laufende Ansicht (X11)
pub const ARG_LIVE: &str = "--html-view";

// ───────────────────────────── Vorbereitung des HTML ─────────────────────────────

/// HTML für WebKit vorbereiten: eingebettete Bilder (cid:) einsetzen, Zeichensatz festlegen
/// und eine Content-Security-Policy voranstellen.
pub fn prepare(html: &str, inline: &HashMap<String, Arc<Vec<u8>>>, remote: bool) -> String {
    let html = html.replace('\0', "");
    let html = inline_cids(&html, inline);
    let ext = if remote { " http: https:" } else { "" };
    let head = format!(
        "<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         img-src data:{ext}; style-src 'unsafe-inline' data:{ext}; font-src data:{ext}; form-action 'none'\">"
    );
    let at = insert_pos(&html);
    let mut out = String::with_capacity(html.len() + head.len());
    out.push_str(&html[..at]);
    out.push_str(&head);
    out.push_str(&html[at..]);
    out
}

/// Stelle direkt nach `<head>`, sonst nach `<html>`, sonst nach dem Doctype, sonst Anfang.
/// (Vor dem Doctype darf nichts stehen – sonst ändert sich der Darstellungsmodus.)
fn insert_pos(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let after_tag = |name: &str| -> Option<usize> {
        let mut from = 0;
        while let Some(p) = lower[from..].find(name).map(|p| p + from) {
            let next = lower.as_bytes().get(p + name.len()).copied();
            if matches!(next, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
                return lower[p..].find('>').map(|e| p + e + 1);
            }
            from = p + name.len();
        }
        None
    };
    after_tag("<head")
        .or_else(|| after_tag("<html"))
        .or_else(|| {
            let t = lower.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
            t.starts_with("<!doctype").then(|| lower.len() - t.len() + t.find('>').map_or(0, |e| e + 1))
        })
        .unwrap_or(0)
}

/// `cid:…`-Verweise (in Attributen und CSS) durch data:-URLs der eingebetteten Teile ersetzen.
fn inline_cids(html: &str, inline: &HashMap<String, Arc<Vec<u8>>>) -> String {
    if inline.is_empty() {
        return html.to_string();
    }
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(p) = lower[from..].find("cid:").map(|p| p + from) {
        let start = p + 4;
        let end = lower[start..]
            .find(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ' ' | '\t' | '\r' | '\n' | '>' | '<'))
            .map_or(lower.len(), |e| start + e);
        from = end.max(start);
        let id = percent_decode(&lower[start..end]);
        let Some(data) = inline.get(id.trim_matches(['<', '>'])) else { continue };
        out.push_str(&html[last..p]);
        out.push_str("data:");
        out.push_str(mime_of(data));
        out.push_str(";base64,");
        out.push_str(&base64::engine::general_purpose::STANDARD.encode(data.as_slice()));
        last = end;
    }
    out.push_str(&html[last..]);
    out
}

fn mime_of(b: &[u8]) -> &'static str {
    if let Ok(f) = image::guess_format(b) {
        return f.to_mime_type();
    }
    let head = String::from_utf8_lossy(&b[..b.len().min(256)]).to_ascii_lowercase();
    if head.contains("<svg") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Externe Inhalte, die nicht als `<img>` vorkommen (CSS-Hintergründe, Stylesheets, Webfonts).
pub fn count_remote_extras(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let mut n = 0;
    for pat in ["url(http", "url('http", "url(\"http", "url(//", "url('//", "url(\"//", "@import", "background=\"http", "background='http", "background=http"] {
        n += lower.matches(pat).count();
    }
    let mut from = 0;
    while let Some(p) = lower[from..].find("<link").map(|p| p + from) {
        let end = lower[p..].find('>').map_or(lower.len(), |e| p + e);
        let tag = &lower[p..end];
        if tag.contains("http") || tag.contains("href=\"//") || tag.contains("href='//") {
            n += 1;
        }
        from = end.max(p + 5);
    }
    n
}

// ─────────────────────────────── Rivet-Seite ───────────────────────────────

pub type Key = (String, u32, bool);

/// Fertig dargestellte Mail
pub struct Page {
    /// Kacheln von oben nach unten: (Textur, y in Pixeln, Höhe in Pixeln)
    pub tiles: Vec<(TextureHandle, usize, usize)>,
    pub size: [usize; 2],
    /// Link-Flächen in Bildpixeln
    pub links: Vec<(egui::Rect, String)>,
    pub css_width: u32,
    pub zoom: f32,
    pub cut: bool,
}

pub enum Show {
    Page(Arc<Page>),
    Pending,
    /// WebKit nicht verfügbar oder Darstellung fehlgeschlagen → eingebauter Renderer
    Fallback,
}

#[derive(Default)]
struct Slot {
    page: Option<Arc<Page>>,
    pending: bool,
    failed: bool,
    used: u64,
}

struct Job {
    key: Key,
    html: String,
    width: u32,
    zoom: f32,
    remote: bool,
}

enum Outcome {
    Ok { w: usize, h: usize, tiles: Vec<ColorImage>, links: Vec<(egui::Rect, String)>, cut: bool },
    Unavailable(String),
    Failed(String),
    Cancelled,
}

type Done = Arc<Mutex<Vec<(Key, u32, f32, Outcome)>>>;

pub struct Web {
    slots: HashMap<Key, Slot>,
    done: Done,
    jobs: Option<mpsc::Sender<Job>>,
    unavailable: bool,
    tick: u64,
    ctx: egui::Context,
}

impl Web {
    pub fn new(ctx: egui::Context) -> Self {
        let unavailable = std::env::var_os("RIVET_NO_WEBKIT").is_some();
        Web { slots: HashMap::new(), done: Arc::default(), jobs: None, unavailable, tick: 0, ctx }
    }

    /// Fertige Darstellungen übernehmen (einmal pro Bild aufrufen).
    pub fn poll(&mut self) {
        self.tick += 1;
        let done: Vec<_> = std::mem::take(&mut *self.done.lock().unwrap_or_else(|e| e.into_inner()));
        for (key, width, zoom, out) in done {
            let slot = self.slots.entry(key.clone()).or_default();
            slot.pending = false;
            match out {
                Outcome::Ok { w, h, tiles, links, cut } => {
                    let mut y = 0;
                    let tiles = tiles
                        .into_iter()
                        .enumerate()
                        .map(|(i, img)| {
                            let th = img.height();
                            let tex = self.ctx.load_texture(format!("web/{}/{}/{}/{i}", key.0, key.1, key.2), img, TextureOptions::LINEAR);
                            let t = (tex, y, th);
                            y += th;
                            t
                        })
                        .collect();
                    slot.page = Some(Arc::new(Page { tiles, size: [w, h], links, css_width: width, zoom, cut }));
                }
                Outcome::Unavailable(e) => {
                    eprintln!("rivet: WebKit nicht verfügbar – eingebaute HTML-Ansicht ({e})");
                    self.unavailable = true;
                }
                Outcome::Failed(e) => {
                    eprintln!("rivet: HTML-Darstellung fehlgeschlagen: {e}");
                    slot.failed = true;
                }
                Outcome::Cancelled => {}
            }
        }
        if self.slots.len() > MAX_PAGES {
            let mut idle: Vec<_> = self.slots.iter().filter(|(_, s)| !s.pending).map(|(k, s)| (s.used, k.clone())).collect();
            idle.sort();
            for (_, k) in idle.into_iter().take(self.slots.len() - MAX_PAGES) {
                self.slots.remove(&k);
            }
        }
    }

    /// Darstellung für die angegebene Breite (CSS-Pixel = egui-Punkte) holen bzw. anfordern.
    pub fn get(&mut self, key: &Key, width: u32, zoom: f32, html: impl FnOnce() -> String) -> Show {
        if self.unavailable {
            return Show::Fallback;
        }
        let tick = self.tick;
        let slot = self.slots.entry(key.clone()).or_default();
        slot.used = tick;
        if slot.failed {
            return Show::Fallback;
        }
        let fits = slot.page.as_ref().is_some_and(|p| p.css_width == width && (p.zoom - zoom).abs() < 0.01);
        if !fits && !slot.pending {
            slot.pending = true;
            let tx = self.jobs.get_or_insert_with(|| spawn_worker(self.done.clone(), self.ctx.clone()));
            let _ = tx.send(Job { key: key.clone(), html: html(), width, zoom, remote: key.2 });
        }
        match &slot.page {
            Some(p) => Show::Page(p.clone()),
            None => Show::Pending,
        }
    }
}

// ─────────────────────────── Prozess-Steuerung (Rivet) ───────────────────────────

#[derive(Serialize, Deserialize)]
struct Request {
    html: String,
    width: u32,
    zoom: f64,
    remote: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct Header {
    ok: bool,
    unavailable: bool,
    error: String,
    w: usize,
    h: usize,
    cut: bool,
    /// x, y, Breite, Höhe (Bildpixel), Ziel
    links: Vec<(f32, f32, f32, f32, String)>,
}

struct Proc {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_proc() -> std::io::Result<Proc> {
    // /proc/self/exe funktioniert auch, wenn die Programmdatei inzwischen ersetzt wurde
    let exe = if cfg!(target_os = "linux") { "/proc/self/exe".into() } else { std::env::current_exe()? };
    let mut child = Command::new(exe)
        .arg(ARG)
        .env("NO_AT_BRIDGE", "1")
        .env("GDK_SCALE", "1")
        .env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
        .env("WEBKIT_DISABLE_COMPOSITING_MODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = BufWriter::new(child.stdin.take().ok_or_else(|| std::io::Error::other("stdin"))?);
    let stdout = BufReader::new(child.stdout.take().ok_or_else(|| std::io::Error::other("stdout"))?);
    Ok(Proc { child, stdin, stdout })
}

fn spawn_worker(done: Done, ctx: egui::Context) -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    // Wachhund: beendet den Hilfsprozess, wenn eine Darstellung hängt
    let deadline: Arc<Mutex<Option<(Instant, u32)>>> = Arc::default();
    {
        let deadline = deadline.clone();
        let _ = thread::Builder::new().name("web-wachhund".into()).spawn(move || loop {
            thread::sleep(Duration::from_millis(250));
            let d = *deadline.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((t, pid)) = d {
                if Instant::now() > t {
                    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                }
            }
        });
    }
    let _ = thread::Builder::new().name("web".into()).spawn(move || {
        let mut proc: Option<Proc> = None;
        let mut crashes = 0;
        let finish = |key: Key, w: u32, z: f32, o: Outcome| {
            done.lock().unwrap_or_else(|e| e.into_inner()).push((key, w, z, o));
            ctx.request_repaint();
        };
        while let Ok(mut job) = rx.recv() {
            // nur der neueste Auftrag zählt (die Auswahl hat sich inzwischen geändert)
            while let Ok(newer) = rx.try_recv() {
                finish(job.key, job.width, job.zoom, Outcome::Cancelled);
                job = newer;
            }
            if proc.is_none() {
                match spawn_proc() {
                    Ok(p) => proc = Some(p),
                    Err(e) => {
                        finish(job.key, job.width, job.zoom, Outcome::Unavailable(e.to_string()));
                        continue;
                    }
                }
            }
            let p = proc.as_mut().expect("Prozess");
            *deadline.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now() + DEADLINE, p.child.id()));
            let res = render_remote(p, &job);
            *deadline.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let out = match res {
                Ok(o) => {
                    crashes = 0;
                    o
                }
                Err(e) => {
                    proc = None; // Prozess neu starten
                    crashes += 1;
                    if crashes >= 3 {
                        Outcome::Unavailable(format!("wiederholt abgestürzt: {e}"))
                    } else {
                        Outcome::Failed(e)
                    }
                }
            };
            if matches!(out, Outcome::Unavailable(_)) {
                proc = None;
            }
            finish(job.key, job.width, job.zoom, out);
        }
    });
    tx
}

fn render_remote(p: &mut Proc, job: &Job) -> Result<Outcome, String> {
    let req = Request { html: job.html.clone(), width: job.width, zoom: job.zoom as f64, remote: job.remote };
    write_frame(&mut p.stdin, &serde_json::to_vec(&req).map_err(|e| e.to_string())?).map_err(|e| format!("senden: {e}"))?;
    let head = read_frame(&mut p.stdout).map_err(|e| format!("lesen: {e}"))?.ok_or("Prozess beendet")?;
    let h: Header = serde_json::from_slice(&head).map_err(|e| e.to_string())?;
    if h.unavailable {
        return Ok(Outcome::Unavailable(h.error));
    }
    if !h.ok {
        return Ok(Outcome::Failed(h.error));
    }
    if h.w == 0 || h.h == 0 || h.w > MAX_W || h.h > MAX_H {
        return Err(format!("ungültige Größe {}×{}", h.w, h.h));
    }
    let mut px = vec![0u8; h.w * h.h * 4];
    p.stdout.read_exact(&mut px).map_err(|e| format!("Bild lesen: {e}"))?;
    let tiles = px
        .chunks(h.w * 4 * TILE)
        .map(|c| ColorImage::from_rgba_premultiplied([h.w, c.len() / (h.w * 4)], c))
        .collect();
    let links = h
        .links
        .into_iter()
        .map(|(x, y, w, hh, l)| (egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, hh)), l))
        .collect();
    Ok(Outcome::Ok { w: h.w, h: h.h, tiles, links, cut: h.cut })
}

fn write_frame(w: &mut impl Write, data: &[u8]) -> std::io::Result<()> {
    w.write_all(&(data.len() as u32).to_le_bytes())?;
    w.write_all(data)?;
    w.flush()
}

fn read_frame(r: &mut impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_le_bytes(len) as usize;
    if n > 256 << 20 {
        return Err(std::io::Error::other("Nachricht zu groß"));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    Ok(Some(buf))
}

// ─────────────────────────────── Hilfsprozess ───────────────────────────────

/// Einstieg für `rivet --html-view`
pub fn live_main() -> ! {
    LIVE.store(true, std::sync::atomic::Ordering::Relaxed);
    let code = match child::run_live() {
        Ok(()) => 0,
        Err(e) => {
            emit(serde_json::json!({ "ev": "failed", "error": e }), &[]);
            1
        }
    };
    std::process::exit(code)
}

/// Einstieg für `rivet --render-html`
pub fn child_main() -> ! {
    let code = match child::run() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("rivet-render: {e}");
            1
        }
    };
    std::process::exit(code)
}

mod child {
    use super::*;
    use libloading::Library;
    use std::{
        cell::{Cell, RefCell},
        sync::Mutex,
        ffi::{c_char, c_int, c_void, CStr, CString},
        ptr::null_mut,
        sync::OnceLock,
    };

    type P = *mut c_void;
    type Async = unsafe extern "C" fn(P, P, P);

    struct Libs {
        gtk: Library,
        wk: Library,
        jsc: Library,
        gobj: Library,
        glib: Library,
        cairo: Library,
        gdk: Library,
        x11: Library,
    }

    macro_rules! api {
        ($($lib:ident $name:ident ($($a:ty),*) $(-> $r:ty)?;)*) => {
            #[allow(non_snake_case)]
            struct Api { $($name: unsafe extern "C" fn($($a),*) $(-> $r)?,)* }
            impl Api {
                unsafe fn load(l: &Libs) -> Result<Api, String> {
                    Ok(Api { $($name: *unsafe { l.$lib.get::<unsafe extern "C" fn($($a),*) $(-> $r)?>(concat!(stringify!($name), "\0").as_bytes()) }
                        .map_err(|e| e.to_string())?,)* })
                }
            }
        };
    }

    api! {
        gtk gtk_init_check(*mut c_int, P) -> c_int;
        gtk gtk_offscreen_window_new() -> P;
        gtk gtk_container_add(P, P);
        gtk gtk_widget_set_size_request(P, c_int, c_int);
        gtk gtk_window_resize(P, c_int, c_int);
        gtk gtk_widget_show_all(P);
        glib g_main_context_iteration(P, c_int) -> c_int;
        glib g_timeout_add(u32, unsafe extern "C" fn(P) -> c_int, P) -> u32;
        glib g_free(P);
        glib g_error_free(P);
        gobj g_signal_connect_data(P, *const c_char, P, P, P, c_int) -> std::ffi::c_ulong;
        gobj g_object_unref(P);
        wk webkit_web_context_new_ephemeral() -> P;
        wk webkit_web_context_set_sandbox_enabled(P, c_int);
        wk webkit_web_context_get_website_data_manager(P) -> P;
        wk webkit_website_data_manager_set_network_proxy_settings(P, c_int, P);
        wk webkit_network_proxy_settings_new(*const c_char, *const *const c_char) -> P;
        wk webkit_web_view_new_with_context(P) -> P;
        wk webkit_web_view_get_settings(P) -> P;
        wk webkit_settings_set_enable_javascript_markup(P, c_int);
        wk webkit_settings_set_enable_webgl(P, c_int);
        wk webkit_settings_set_enable_webaudio(P, c_int);
        wk webkit_settings_set_enable_media(P, c_int);
        wk webkit_settings_set_enable_page_cache(P, c_int);
        wk webkit_settings_set_enable_html5_local_storage(P, c_int);
        wk webkit_settings_set_enable_dns_prefetching(P, c_int);
        wk webkit_web_view_set_background_color(P, *const [f64; 4]);
        wk webkit_web_view_set_zoom_level(P, f64);
        wk webkit_web_view_load_html(P, *const c_char, *const c_char);
        wk webkit_web_view_evaluate_javascript(P, *const c_char, isize, *const c_char, *const c_char, P, Async, P);
        wk webkit_web_view_evaluate_javascript_finish(P, P, *mut P) -> P;
        wk webkit_web_view_get_snapshot(P, c_int, c_int, P, Async, P);
        wk webkit_web_view_get_snapshot_finish(P, P, *mut P) -> P;
        wk webkit_navigation_policy_decision_get_navigation_action(P) -> P;
        wk webkit_navigation_action_get_request(P) -> P;
        wk webkit_uri_request_get_uri(P) -> *const c_char;
        wk webkit_policy_decision_ignore(P);
        jsc jsc_value_to_string(P) -> *mut c_char;
        cairo cairo_surface_flush(P);
        cairo cairo_surface_destroy(P);
        cairo cairo_image_surface_get_data(P) -> *mut u8;
        cairo cairo_image_surface_get_width(P) -> c_int;
        cairo cairo_image_surface_get_height(P) -> c_int;
        cairo cairo_image_surface_get_stride(P) -> c_int;
        cairo cairo_image_surface_get_format(P) -> c_int;
        gtk gtk_widget_realize(P);
        gtk gtk_widget_get_window(P) -> P;
        gtk gtk_window_move(P, c_int, c_int);
        gtk gtk_widget_hide(P);
        gdk gdk_x11_window_get_xid(P) -> std::ffi::c_ulong;
        gdk gdk_x11_get_default_xdisplay() -> P;
        x11 XFlush(P) -> c_int;
        x11 XMapWindow(P, std::ffi::c_ulong) -> c_int;
        x11 XUnmapWindow(P, std::ffi::c_ulong) -> c_int;
        gtk gtk_plug_new(std::ffi::c_ulong) -> P;
        wk webkit_download_get_request(P) -> P;
        wk webkit_download_cancel(P);
        wk webkit_web_view_execute_editing_command(P, *const c_char);
        wk webkit_print_operation_new(P) -> P;
        wk webkit_print_operation_run_dialog(P, P) -> c_int;
        wk webkit_web_view_get_find_controller(P) -> P;
        wk webkit_find_controller_search(P, *const c_char, u32, u32);
        wk webkit_find_controller_search_next(P);
        wk webkit_find_controller_search_previous(P);
        wk webkit_find_controller_search_finish(P);
        wk webkit_context_menu_get_items(P) -> P;
        wk webkit_context_menu_item_get_stock_action(P) -> c_int;
        wk webkit_context_menu_remove(P, P);
        wk webkit_hit_test_result_context_is_link(P) -> c_int;
        wk webkit_hit_test_result_get_link_uri(P) -> *const c_char;
        wk webkit_navigation_action_get_navigation_type(P) -> c_int;
        wk webkit_navigation_action_is_user_gesture(P) -> c_int;
    }

    static API: OnceLock<Api> = OnceLock::new();
    fn api() -> &'static Api {
        API.get().expect("API geladen")
    }

    thread_local! {
        static LOADED: Cell<bool> = const { Cell::new(false) };
        static CRASHED: Cell<bool> = const { Cell::new(false) };
        static JS: RefCell<Option<Result<String, String>>> = const { RefCell::new(None) };
        static SNAP: RefCell<Option<Result<usize, String>>> = const { RefCell::new(None) };
    }

    unsafe fn gerror(e: P) -> String {
        if e.is_null() {
            return "unbekannter Fehler".into();
        }
        // GError { GQuark domain; gint code; gchar *message; }
        let msg = unsafe { *(e as *const u8).add(8).cast::<*const c_char>() };
        let s = if msg.is_null() { String::new() } else { unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
        unsafe { (api().g_error_free)(e) };
        s
    }

    unsafe extern "C" fn on_load_changed(_v: P, event: c_int, _d: P) {
        if event == 3 {
            LOADED.with(|l| l.set(true)); // WEBKIT_LOAD_FINISHED
        }
    }

    unsafe extern "C" fn on_terminated(_v: P, _reason: c_int, _d: P) {
        CRASHED.with(|c| c.set(true));
    }

    /// Navigation (Links, Weiterleitungen, Frames, neue Fenster) verhindern – nur die
    /// eigene Seite (about:blank) darf geladen werden.
    unsafe extern "C" fn on_decide(_v: P, decision: P, kind: c_int, _d: P) -> c_int {
        if kind != 0 && kind != 1 {
            return 0; // Antworten: Standardverhalten
        }
        let a = api();
        let action = unsafe { (a.webkit_navigation_policy_decision_get_navigation_action)(decision) };
        let uri = unsafe {
            let req = if action.is_null() { null_mut() } else { (a.webkit_navigation_action_get_request)(action) };
            let u = if req.is_null() { std::ptr::null() } else { (a.webkit_uri_request_get_uri)(req) };
            if u.is_null() { String::new() } else { CStr::from_ptr(u).to_string_lossy().into_owned() }
        };
        if kind == 0 && uri.starts_with("about:") {
            return 0;
        }
        // nur echte Klicks auf Links öffnen (keine automatischen Weiterleitungen)
        let clicked = !action.is_null()
            && unsafe { (a.webkit_navigation_action_get_navigation_type)(action) == 0 && (a.webkit_navigation_action_is_user_gesture)(action) != 0 };
        if clicked && !uri.is_empty() {
            emit(serde_json::json!({ "ev": "open", "url": uri }), &[]);
        }
        unsafe { (a.webkit_policy_decision_ignore)(decision) };
        1
    }

    unsafe extern "C" fn on_js(src: P, res: P, _d: P) {
        let a = api();
        let mut err: P = null_mut();
        let v = unsafe { (a.webkit_web_view_evaluate_javascript_finish)(src, res, &mut err) };
        let r = if v.is_null() {
            Err(unsafe { gerror(err) })
        } else {
            let s = unsafe { (a.jsc_value_to_string)(v) };
            let out = if s.is_null() { String::new() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() };
            unsafe {
                (a.g_free)(s.cast());
                (a.g_object_unref)(v);
            }
            Ok(out)
        };
        JS.with(|j| *j.borrow_mut() = Some(r));
    }

    unsafe extern "C" fn on_snapshot(src: P, res: P, _d: P) {
        let mut err: P = null_mut();
        let s = unsafe { (api().webkit_web_view_get_snapshot_finish)(src, res, &mut err) };
        let r = if s.is_null() { Err(unsafe { gerror(err) }) } else { Ok(s as usize) };
        SNAP.with(|x| *x.borrow_mut() = Some(r));
    }

    unsafe extern "C" fn tick(_d: P) -> c_int {
        1 // nur aufwecken, damit Zeitlimits greifen
    }

    fn pump_until(limit: Duration, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + limit;
        while !done() {
            if Instant::now() > end {
                return false;
            }
            unsafe { (api().g_main_context_iteration)(null_mut(), 1) };
        }
        true
    }

    fn pump_for(d: Duration) {
        let end = Instant::now() + d;
        pump_until(d, || Instant::now() > end);
    }

    unsafe fn connect(obj: P, sig: &str, cb: P) {
        let s = CString::new(sig).expect("Signalname");
        unsafe { (api().g_signal_connect_data)(obj, s.as_ptr(), cb, null_mut(), null_mut(), 0) };
    }

    struct View {
        win: P,
        view: P,
        data: P,
        blocked: P,
    }

    const SCRIPT: &str = r#"(function(){
  var d=document.documentElement,b=document.body;
  var w=Math.max(d.scrollWidth,b?b.scrollWidth:0),h=Math.max(d.scrollHeight,b?b.scrollHeight:0);
  var L=[],as=document.querySelectorAll('a[href]');
  function add(r,href){if(r.width>0&&r.height>0&&L.length<4000)L.push([r.left+scrollX,r.top+scrollY,r.width,r.height,href]);}
  for(var i=0;i<as.length;i++){
    var a=as[i],href=a.href||a.getAttribute('href')||'';if(!href)continue;
    var rs=a.getClientRects();for(var j=0;j<rs.length;j++)add(rs[j],href);
    var im=a.querySelectorAll('img,table,div');for(var k=0;k<im.length&&k<50;k++)add(im[k].getBoundingClientRect(),href);
  }
  return JSON.stringify({w:w,h:h,links:L});
})()"#;

    #[derive(Deserialize)]
    struct Measure {
        links: Vec<(f32, f32, f32, f32, String)>,
    }

    pub fn run() -> Result<(), String> {
        let mut stdin = std::io::stdin().lock();
        let mut stdout = BufWriter::new(std::io::stdout().lock());
        let view = match unsafe { init(false) } {
            Ok(v) => v,
            Err(e) => {
                // erste Anfrage abwarten, dann „nicht verfügbar“ melden
                if read_frame(&mut stdin).ok().flatten().is_some() {
                    let h = Header { unavailable: true, error: e.clone(), ..Default::default() };
                    let _ = write_frame(&mut stdout, &serde_json::to_vec(&h).unwrap_or_default());
                }
                return Err(e);
            }
        };
        while let Some(req) = read_frame(&mut stdin).map_err(|e| e.to_string())? {
            let req: Request = serde_json::from_slice(&req).map_err(|e| e.to_string())?;
            match unsafe { render(&view, &req) } {
                Ok((h, px)) => {
                    write_frame(&mut stdout, &serde_json::to_vec(&h).unwrap_or_default()).map_err(|e| e.to_string())?;
                    stdout.write_all(&px).and_then(|_| stdout.flush()).map_err(|e| e.to_string())?;
                }
                Err(e) => {
                    let h = Header { error: e, ..Default::default() };
                    write_frame(&mut stdout, &serde_json::to_vec(&h).unwrap_or_default()).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }

    unsafe fn init(live: bool) -> Result<View, String> {
        let open = |n: &str| unsafe { Library::new(n) }.map_err(|e| format!("{n}: {e}"));
        let libs = Libs {
            gtk: open("libgtk-3.so.0")?,
            wk: open("libwebkit2gtk-4.1.so.0")?,
            jsc: open("libjavascriptcoregtk-4.1.so.0")?,
            gobj: open("libgobject-2.0.so.0")?,
            glib: open("libglib-2.0.so.0")?,
            cairo: open("libcairo.so.2")?,
            gdk: open("libgdk-3.so.0")?,
            x11: open("libX11.so.6")?,
        };
        let a = unsafe { Api::load(&libs) }?;
        std::mem::forget(libs); // Bibliotheken bleiben bis Prozessende geladen
        let _ = API.set(a);
        let a = api();
        unsafe {
            if (a.gtk_init_check)(null_mut(), null_mut()) == 0 {
                return Err("keine grafische Sitzung".into());
            }
            (a.g_timeout_add)(25, tick, null_mut());
            let ctx = (a.webkit_web_context_new_ephemeral)();
            // Web-Prozess in einer Sandbox (bubblewrap), sofern vorhanden
            if std::path::Path::new("/usr/bin/bwrap").exists() {
                (a.webkit_web_context_set_sandbox_enabled)(ctx, 1);
            }
            let data = (a.webkit_web_context_get_website_data_manager)(ctx);
            // Proxy, den es nicht gibt: so kann keine Verbindung nach außen entstehen
            let proxy = CString::new("http://127.0.0.1:9").expect("Proxy");
            let blocked = (a.webkit_network_proxy_settings_new)(proxy.as_ptr(), std::ptr::null());
            (a.webkit_website_data_manager_set_network_proxy_settings)(data, 2, blocked);
            let view = (a.webkit_web_view_new_with_context)(ctx);
            let s = (a.webkit_web_view_get_settings)(view);
            (a.webkit_settings_set_enable_javascript_markup)(s, 0);
            (a.webkit_settings_set_enable_webgl)(s, 0);
            (a.webkit_settings_set_enable_webaudio)(s, 0);
            (a.webkit_settings_set_enable_media)(s, 0);
            (a.webkit_settings_set_enable_page_cache)(s, 0);
            (a.webkit_settings_set_enable_html5_local_storage)(s, 0);
            (a.webkit_settings_set_enable_dns_prefetching)(s, 0);
            (a.webkit_web_view_set_background_color)(view, &[1.0, 1.0, 1.0, 1.0]);
            connect(view, "load-changed", on_load_changed as P);
            connect(view, "web-process-terminated", on_terminated as P);
            connect(view, "decide-policy", on_decide as P);
            // eingebettet: das Fenster entsteht erst beim Einbetten (GtkPlug, siehe Attach)
            let win = if live { null_mut() } else { (a.gtk_offscreen_window_new)() };
            if !live {
                (a.gtk_container_add)(win, view);
            }
            if live {
                connect(view, "mouse-target-changed", on_target as P);
                connect(view, "button-press-event", on_press as P);
                connect(view, "context-menu", on_context_menu as P);
                connect(ctx, "download-started", on_download as P);
                let fc = (a.webkit_web_view_get_find_controller)(view);
                connect(fc, "found-text", on_found as P);
                connect(fc, "failed-to-find-text", on_not_found as P);
            } else {
                (a.gtk_widget_set_size_request)(view, 600, 300);
                (a.gtk_widget_show_all)(win);
            }
            Ok(View { win, view, data, blocked })
        }
    }

    unsafe fn render(v: &View, req: &Request) -> Result<(Header, Vec<u8>), String> {
        let a = api();
        let zoom = req.zoom.clamp(0.5, 4.0);
        let wpx = ((req.width.clamp(200, 4000) as f64) * zoom).round() as c_int;
        let html = CString::new(req.html.as_str()).map_err(|e| e.to_string())?;
        LOADED.with(|l| l.set(false));
        CRASHED.with(|c| c.set(false));
        unsafe {
            if req.remote {
                (a.webkit_website_data_manager_set_network_proxy_settings)(v.data, 0, null_mut());
            } else {
                (a.webkit_website_data_manager_set_network_proxy_settings)(v.data, 2, v.blocked);
            }
            (a.gtk_widget_set_size_request)(v.view, wpx, 300);
            (a.gtk_window_resize)(v.win, wpx, 300);
            (a.webkit_web_view_set_zoom_level)(v.view, zoom);
            (a.webkit_web_view_load_html)(v.view, html.as_ptr(), std::ptr::null());
        }
        let limit = if req.remote { Duration::from_secs(15) } else { Duration::from_secs(8) };
        pump_until(limit, || LOADED.with(|l| l.get()) || CRASHED.with(|c| c.get()));
        if CRASHED.with(|c| c.get()) {
            return Err("WebKit-Prozess abgestürzt".into());
        }
        pump_for(Duration::from_millis(60)); // Layout und Schriften setzen

        JS.with(|j| *j.borrow_mut() = None);
        let script = CString::new(SCRIPT).expect("Skript");
        unsafe {
            (a.webkit_web_view_evaluate_javascript)(v.view, script.as_ptr(), -1, std::ptr::null(), std::ptr::null(), null_mut(), on_js, null_mut());
        }
        pump_until(Duration::from_secs(5), || JS.with(|j| j.borrow().is_some()));
        let measure: Option<Measure> = JS.with(|j| j.borrow_mut().take()).and_then(|r| r.ok()).and_then(|s| serde_json::from_str(&s).ok());

        SNAP.with(|s| *s.borrow_mut() = None);
        unsafe { (a.webkit_web_view_get_snapshot)(v.view, 1, 0, null_mut(), on_snapshot, null_mut()) }; // ganzes Dokument
        if !pump_until(Duration::from_secs(10), || SNAP.with(|s| s.borrow().is_some())) {
            return Err("Zeitüberschreitung beim Zeichnen".into());
        }
        let surface = SNAP.with(|s| s.borrow_mut().take()).ok_or("kein Bild")?? as P;
        let out = unsafe { copy_surface(surface) };
        unsafe { (a.cairo_surface_destroy)(surface) };
        let (w, h, cut, px) = out?;
        let scale = zoom as f32;
        let links = measure
            .map(|m| m.links)
            .unwrap_or_default()
            .into_iter()
            .map(|(x, y, lw, lh, l)| (x * scale, y * scale, lw * scale, lh * scale, l))
            .filter(|l| l.1 < h as f32 && l.4.len() < 8192)
            .collect();
        Ok((Header { ok: true, w, h, cut, links, ..Default::default() }, px))
    }

    // ───────────────────────── eingebettete Ansicht (X11) ─────────────────────────

    static CMDS: Mutex<Vec<LiveCmd>> = Mutex::new(Vec::new());
    static EOF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    struct LiveState {
        v: View,
        shown: bool,
        hide_after_cover: bool,
        find: String,
        hover: Option<String>,
        busy: bool,
    }

    thread_local! {
        static LV: RefCell<Option<LiveState>> = const { RefCell::new(None) };
    }

    pub fn run_live() -> Result<(), String> {
        let v = unsafe { init(true) }?;
        LV.with(|l| *l.borrow_mut() = Some(LiveState { v, shown: false, hide_after_cover: false, find: String::new(), hover: None, busy: false }));
        // Befehle (JSON-Zeilen) in einem eigenen Thread lesen; die GTK-Schleife holt sie ab
        thread::spawn(|| {
            use std::io::BufRead;
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if let Ok(c) = serde_json::from_str::<LiveCmd>(&line) {
                    CMDS.lock().unwrap_or_else(|e| e.into_inner()).push(c);
                }
            }
            EOF.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        unsafe { (api().g_timeout_add)(8, live_tick, null_mut()) };
        emit(serde_json::json!({ "ev": "ready" }), &[]);
        while !EOF.load(std::sync::atomic::Ordering::Relaxed) {
            unsafe { (api().g_main_context_iteration)(null_mut(), 1) };
        }
        Ok(())
    }

    unsafe extern "C" fn live_tick(_d: P) -> c_int {
        let cmds: Vec<LiveCmd> = std::mem::take(&mut *CMDS.lock().unwrap_or_else(|e| e.into_inner()));
        for c in cmds {
            // Drucken öffnet einen Dialog mit eigener Ereignisschleife → kein gleichzeitiger Zugriff
            let print = matches!(c, LiveCmd::Print);
            let view = LV.with(|l| {
                let mut l = l.borrow_mut();
                let s = l.as_mut()?;
                if s.busy {
                    return None;
                }
                if print {
                    s.busy = true;
                    return Some(s.v.view);
                }
                unsafe { handle(s, c) };
                None
            });
            if let Some(view) = view {
                let a = api();
                unsafe {
                    let op = (a.webkit_print_operation_new)(view);
                    (a.webkit_print_operation_run_dialog)(op, null_mut());
                    (a.g_object_unref)(op);
                }
                LV.with(|l| l.borrow_mut().as_mut().map(|s| s.busy = false));
            }
        }
        1
    }

    unsafe fn handle(s: &mut LiveState, c: LiveCmd) {
        let a = api();
        let v = &s.v;
        unsafe {
            match c {
                LiveCmd::Attach { parent } => {
                    if !v.win.is_null() {
                        return;
                    }
                    // GtkPlug ist GTKs Fenstertyp zum Einbetten in fremde Fenster; anders als ein
                    // gewöhnliches Fenster wartet er nicht auf Zeichensignale des Fenstermanagers.
                    let plug = (a.gtk_plug_new)(parent as std::ffi::c_ulong);
                    (a.gtk_container_add)(plug, v.view);
                    (a.gtk_widget_realize)(plug);
                    s.v.win = plug;
                }
                LiveCmd::Load { html, remote, zoom } => {
                    let Ok(html) = CString::new(html) else { return };
                    if remote {
                        (a.webkit_website_data_manager_set_network_proxy_settings)(v.data, 0, null_mut());
                    } else {
                        (a.webkit_website_data_manager_set_network_proxy_settings)(v.data, 2, v.blocked);
                    }
                    (a.webkit_web_view_set_zoom_level)(v.view, zoom.clamp(0.3, 5.0));
                    (a.webkit_web_view_load_html)(v.view, html.as_ptr(), std::ptr::null());
                    s.find.clear();
                }
                LiveCmd::Geom { x, y, w, h } => {
                    s.hide_after_cover = false;
                    if v.win.is_null() {
                        return;
                    }
                    (a.gtk_window_move)(v.win, x, y);
                    (a.gtk_window_resize)(v.win, w.max(1), h.max(1));
                    if !s.shown {
                        (a.gtk_widget_show_all)(v.win);
                        // ohne XEmbed-fähigen Gastgeber zeigt sich ein GtkPlug nicht selbst
                        let d = (a.gdk_x11_get_default_xdisplay)();
                        (a.XMapWindow)(d, (a.gdk_x11_window_get_xid)((a.gtk_widget_get_window)(v.win)));
                        (a.XFlush)(d);
                        s.shown = true;
                    }
                }
                LiveCmd::Hide { cover } => {
                    if !s.shown {
                        return;
                    }
                    if cover {
                        s.hide_after_cover = true;
                        (a.webkit_web_view_get_snapshot)(v.view, 0, 0, null_mut(), on_cover, null_mut()); // sichtbarer Bereich
                    } else {
                        hide_win(v.win);
                        s.shown = false;
                    }
                }
                LiveCmd::Copy => (a.webkit_web_view_execute_editing_command)(v.view, c"Copy".as_ptr()),
                LiveCmd::SelectAll => (a.webkit_web_view_execute_editing_command)(v.view, c"SelectAll".as_ptr()),
                LiveCmd::Print => {}
                LiveCmd::Find { text, back } => {
                    let fc = (a.webkit_web_view_get_find_controller)(v.view);
                    if text.is_empty() {
                        (a.webkit_find_controller_search_finish)(fc);
                        s.find.clear();
                    } else if text == s.find {
                        if back {
                            (a.webkit_find_controller_search_previous)(fc);
                        } else {
                            (a.webkit_find_controller_search_next)(fc);
                        }
                    } else if let Ok(t) = CString::new(text.as_str()) {
                        // Groß/klein egal (1), am Ende von vorn (16), rückwärts (8)
                        (a.webkit_find_controller_search)(fc, t.as_ptr(), 1 | 16 | if back { 8 } else { 0 }, 10_000);
                        s.find = text;
                    }
                }
                LiveCmd::Scroll { to } => {
                    let js = match to.as_str() {
                        "page_down" => c"window.scrollBy(0, innerHeight * 0.9)",
                        "page_up" => c"window.scrollBy(0, -innerHeight * 0.9)",
                        "home" => c"window.scrollTo(0, 0)",
                        "end" => c"window.scrollTo(0, document.documentElement.scrollHeight)",
                        _ => return,
                    };
                    (a.webkit_web_view_evaluate_javascript)(v.view, js.as_ptr(), -1, std::ptr::null(), std::ptr::null(), null_mut(), on_js_ignore, null_mut());
                }
            }
        }
    }

    unsafe fn hide_win(win: P) {
        let a = api();
        unsafe {
            let d = (a.gdk_x11_get_default_xdisplay)();
            (a.XUnmapWindow)(d, (a.gdk_x11_window_get_xid)((a.gtk_widget_get_window)(win)));
            (a.gtk_widget_hide)(win);
            (a.XFlush)(d);
        }
    }

    unsafe extern "C" fn on_js_ignore(src: P, res: P, _d: P) {
        let a = api();
        let mut err: P = null_mut();
        let v = unsafe { (a.webkit_web_view_evaluate_javascript_finish)(src, res, &mut err) };
        unsafe {
            if v.is_null() {
                let _ = gerror(err);
            } else {
                (a.g_object_unref)(v);
            }
        }
    }

    unsafe extern "C" fn on_cover(src: P, res: P, _d: P) {
        let a = api();
        let mut err: P = null_mut();
        let surf = unsafe { (a.webkit_web_view_get_snapshot_finish)(src, res, &mut err) };
        if surf.is_null() {
            let _ = unsafe { gerror(err) };
        } else {
            if let Ok((w, h, _, px)) = unsafe { copy_surface(surf) } {
                emit(serde_json::json!({ "ev": "cover", "w": w, "h": h }), &px);
            }
            unsafe { (a.cairo_surface_destroy)(surf) };
        }
        LV.with(|l| {
            if let Some(s) = l.borrow_mut().as_mut() {
                if s.hide_after_cover {
                    unsafe { hide_win(s.v.win) };
                    s.shown = false;
                    s.hide_after_cover = false;
                }
            }
        });
    }

    unsafe extern "C" fn on_target(_v: P, hit: P, _mods: u32, _d: P) {
        let a = api();
        let url = unsafe {
            if (a.webkit_hit_test_result_context_is_link)(hit) != 0 {
                let u = (a.webkit_hit_test_result_get_link_uri)(hit);
                (!u.is_null()).then(|| CStr::from_ptr(u).to_string_lossy().into_owned())
            } else {
                None
            }
        };
        let changed = LV.with(|l| {
            let mut l = l.borrow_mut();
            let Some(s) = l.as_mut() else { return false };
            let c = s.hover != url;
            s.hover = url.clone();
            c
        });
        if changed {
            emit(serde_json::json!({ "ev": "hover", "url": url }), &[]);
        }
    }

    /// „Bild speichern unter …“: WebKit lädt nichts herunter – Rivet zeigt den Speichern-Dialog
    unsafe extern "C" fn on_download(_ctx: P, download: P, _d: P) {
        let a = api();
        let uri = unsafe {
            let req = (a.webkit_download_get_request)(download);
            let u = if req.is_null() { std::ptr::null() } else { (a.webkit_uri_request_get_uri)(req) };
            let uri = if u.is_null() { String::new() } else { CStr::from_ptr(u).to_string_lossy().into_owned() };
            (a.webkit_download_cancel)(download);
            uri
        };
        if !uri.is_empty() {
            emit(serde_json::json!({ "ev": "save_image", "url": uri }), &[]);
        }
    }

    unsafe extern "C" fn on_press(_w: P, _ev: P, _d: P) -> c_int {
        emit(serde_json::json!({ "ev": "focus" }), &[]);
        0
    }

    unsafe extern "C" fn on_found(_fc: P, count: u32, _d: P) {
        emit(serde_json::json!({ "ev": "found", "count": count }), &[]);
    }

    unsafe extern "C" fn on_not_found(_fc: P, _d: P) {
        emit(serde_json::json!({ "ev": "found", "count": 0 }), &[]);
    }

    /// Kontextmenü auf sinnvolle Einträge beschränken: Link öffnen/kopieren, Bild kopieren,
    /// Kopieren, Alles auswählen (kein Neu laden, Zurück, Untersuchen, Herunterladen …)
    unsafe extern "C" fn on_context_menu(_v: P, menu: P, _ev: P, _hit: P, _d: P) -> c_int {
        #[repr(C)]
        struct GList {
            data: P,
            next: *const GList,
            prev: *const GList,
        }
        let a = api();
        let mut drop = vec![];
        let mut keep = 0;
        unsafe {
            let mut l = (a.webkit_context_menu_get_items)(menu) as *const GList;
            while !l.is_null() {
                let item = (*l).data;
                match (a.webkit_context_menu_item_get_stock_action)(item) {
                    // 6 = Bild speichern (wird abgefangen und an Rivet gemeldet)
                    1 | 4 | 6 | 7 | 8 | 14 | 18 => keep += 1,
                    _ => drop.push(item),
                }
                l = (*l).next;
            }
            for item in drop {
                (a.webkit_context_menu_remove)(menu, item);
            }
        }
        (keep == 0) as c_int // nichts übrig → kein Menü
    }

    /// cairo-Bild (BGRA, vormultipliziert) → RGBA (vormultipliziert)
    unsafe fn copy_surface(s: P) -> Result<(usize, usize, bool, Vec<u8>), String> {
        let a = api();
        unsafe {
            (a.cairo_surface_flush)(s);
            let fmt = (a.cairo_image_surface_get_format)(s);
            if fmt != 0 && fmt != 1 {
                return Err(format!("Bildformat {fmt}"));
            }
            let (w, h, stride) = ((a.cairo_image_surface_get_width)(s), (a.cairo_image_surface_get_height)(s), (a.cairo_image_surface_get_stride)(s));
            let data = (a.cairo_image_surface_get_data)(s);
            if data.is_null() || w <= 0 || h <= 0 || stride < w * 4 {
                return Err("leeres Bild".into());
            }
            let (w, h, stride) = (w as usize, h as usize, stride as usize);
            if w > MAX_W {
                return Err(format!("zu breit ({w} px)"));
            }
            let rows = h.min(MAX_H);
            let src = std::slice::from_raw_parts(data, stride * h);
            let mut px = Vec::with_capacity(w * rows * 4);
            for y in 0..rows {
                for p in src[y * stride..y * stride + w * 4].chunks_exact(4) {
                    let alpha = if fmt == 1 { 255 } else { p[3] };
                    px.extend_from_slice(&[p[2], p[1], p[0], alpha]);
                }
            }
            Ok((w, rows, h > rows, px))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_position_and_cids() {
        let mut inline = HashMap::new();
        inline.insert("logo@x".to_string(), Arc::new(vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
        let h = prepare("<!DOCTYPE html><html><head><title>t</title></head><body><img src=\"cid:Logo@X\"><img src='cid:fehlt'></body></html>", &inline, false);
        assert!(h.starts_with("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""));
        assert!(h.contains("img-src data:;"));
        assert!(h.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""));
        assert!(h.contains("src='cid:fehlt'"));
        // ohne head/html: nach dem Doctype; ohne alles: am Anfang; <header> ist kein <head>
        assert!(prepare("<!doctype html><p>x", &HashMap::new(), true).starts_with("<!doctype html><meta charset"));
        assert!(prepare("<header>x</header>", &HashMap::new(), true).starts_with("<meta charset"));
        assert!(prepare("<p>x", &HashMap::new(), true).contains("img-src data: http: https:;"));
        // Garbage
        let _ = prepare("cid:", &inline, false);
        let _ = prepare("<head", &inline, false);
        let _ = prepare("x cid:%zz%4 cid:%", &inline, false);
    }

    #[test]
    fn remote_extras() {
        assert_eq!(count_remote_extras("<td background=\"http://a/b.png\" style=\"background:url('https://x/y.png')\">"), 2);
        assert_eq!(count_remote_extras("<link rel=stylesheet href=\"https://fonts.example/css\"><style>@import 'x.css';</style>"), 2);
        assert_eq!(count_remote_extras("<p style=\"background:url(data:image/png;base64,xx)\">"), 0);
    }
}

// ───────────────────── eingebettete Ansicht: gemeinsame Typen ─────────────────────

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "c", rename_all = "snake_case")]
enum LiveCmd {
    /// in dieses X11-Fenster einbetten
    Attach { parent: u64 },
    Load { html: String, remote: bool, zoom: f64 },
    /// Position und Größe in Gerätepixeln relativ zum Rivet-Fenster; zeigt die Ansicht an
    Geom { x: i32, y: i32, w: i32, h: i32 },
    /// ausblenden; mit `cover` vorher ein Standbild schicken (für überdeckende Dialoge)
    Hide { cover: bool },
    Copy,
    SelectAll,
    Print,
    /// leerer Text beendet die Suche
    Find { text: String, back: bool },
    Scroll { to: String },
}

/// Ausgabe des Hilfsprozesses: eine JSON-Zeile je Ereignis, beim Standbild gefolgt von RGBA-Bytes
static LIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn emit(v: serde_json::Value, bytes: &[u8]) {
    if !LIVE.load(std::sync::atomic::Ordering::Relaxed) {
        return; // Bild-Modus: stdout gehört dem dortigen Protokoll
    }
    static OUT: Mutex<()> = Mutex::new(());
    let _g = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut o = std::io::stdout().lock();
    let mut line = serde_json::to_vec(&v).unwrap_or_default();
    line.push(b'\n');
    let _ = o.write_all(&line).and_then(|_| o.write_all(bytes)).and_then(|_| o.flush());
}

// ───────────────────── eingebettete Ansicht: Steuerung in Rivet ─────────────────────

enum LiveEv {
    Ready,
    Failed(String),
    Hover(Option<String>),
    Open(String),
    Focus,
    Found(u32),
    Cover(ColorImage),
    SaveImage(String),
    ImageData(String, Vec<u8>),
    Exited,
}

/// Echte WebKit-Ansicht im Rivet-Fenster (nur X11): markieren, kopieren, Kontextmenü,
/// suchen, drucken – wie im Browser. Liegt als eigenes Fenster über dem Lesebereich und
/// wird ausgeblendet (durch ein Standbild ersetzt), sobald ein Dialog darüber liegt.
pub struct Live {
    proc: Option<(Child, std::io::BufWriter<ChildStdin>)>,
    events: Arc<Mutex<Vec<LiveEv>>>,
    ready: bool,
    failed: bool,
    loaded: Option<(Key, f32)>,
    want: Option<(egui::Rect, f32)>,
    sent: Option<[i32; 4]>,
    shown: bool,
    cover: Option<TextureHandle>,
    /// Link unter dem Mauszeiger (für die Statusleiste)
    pub hover: Option<String>,
    /// zuletzt in die Mail geklickt → Strg+C/Strg+A gelten der Mail
    pub focus: bool,
    /// Treffer der Suche in der Nachricht
    pub found: Option<u32>,
    opened: Vec<String>,
    saves: Vec<(String, Vec<u8>)>,
    ctx: egui::Context,
}

/// Dateiname für ein gespeichertes Bild: letzter Pfadteil der Adresse, sonst „bild.<Endung>“
fn image_name(url: &str, data: &[u8]) -> String {
    let ext = image::guess_format(data).ok().and_then(|f| f.extensions_str().first().copied()).unwrap_or("png");
    if !url.starts_with("data:") {
        let path = url.split(['?', '#']).next().unwrap_or("");
        let last = path.rsplit('/').next().unwrap_or("");
        let clean: String = last.chars().filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')).take(80).collect();
        if clean.contains('.') && !clean.starts_with('.') {
            return clean;
        }
    }
    format!("bild.{ext}")
}

impl Live {
    pub fn new(ctx: egui::Context) -> Self {
        let off = std::env::var_os("RIVET_NO_WEBKIT").is_some() || std::env::var_os("RIVET_NO_LIVE").is_some();
        Live {
            proc: None,
            events: Arc::default(),
            ready: false,
            failed: off,
            loaded: None,
            want: None,
            sent: None,
            shown: false,
            cover: None,
            hover: None,
            focus: false,
            found: None,
            opened: vec![],
            saves: vec![],
            ctx,
        }
    }

    pub fn active(&self) -> bool {
        self.ready && !self.failed
    }

    /// Hilfsprozess starten (früh, damit die erste Mail sofort erscheint)
    pub fn start(&mut self, parent: u64) {
        if self.proc.is_some() || self.failed {
            return;
        }
        let exe: std::path::PathBuf = if cfg!(target_os = "linux") { "/proc/self/exe".into() } else { return };
        let child = Command::new(exe)
            .arg(ARG_LIVE)
            .env("NO_AT_BRIDGE", "1")
            .env("GDK_BACKEND", "x11")
            .env("GDK_SCALE", "1")
            .env("WEBKIT_DISABLE_DMABUF_RENDERER", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                eprintln!("rivet: HTML-Ansicht nicht gestartet: {e}");
                self.failed = true;
                return;
            }
        };
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            self.failed = true;
            return;
        };
        let (events, ctx) = (self.events.clone(), self.ctx.clone());
        let _ = thread::Builder::new().name("html-ansicht".into()).spawn(move || {
            use std::io::BufRead;
            let mut r = BufReader::new(stdout);
            let mut line = String::new();
            let push = |e: LiveEv| {
                events.lock().unwrap_or_else(|e| e.into_inner()).push(e);
                ctx.request_repaint();
            };
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    push(LiveEv::Exited);
                    return;
                }
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
                let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                match v.get("ev").and_then(|x| x.as_str()).unwrap_or("") {
                    "ready" => push(LiveEv::Ready),
                    "failed" => push(LiveEv::Failed(s("error").unwrap_or_default())),
                    "hover" => push(LiveEv::Hover(s("url"))),
                    "open" => push(LiveEv::Open(s("url").unwrap_or_default())),
                    "focus" => push(LiveEv::Focus),
                    "found" => push(LiveEv::Found(n("count") as u32)),
                    "save_image" => push(LiveEv::SaveImage(s("url").unwrap_or_default())),
                    "cover" => {
                        let (w, h) = (n("w"), n("h"));
                        if w == 0 || h == 0 || w > MAX_W || h > MAX_H {
                            push(LiveEv::Exited);
                            return;
                        }
                        let mut px = vec![0u8; w * h * 4];
                        if r.read_exact(&mut px).is_err() {
                            push(LiveEv::Exited);
                            return;
                        }
                        push(LiveEv::Cover(ColorImage::from_rgba_premultiplied([w, h], &px)));
                    }
                    _ => {}
                }
            }
        });
        self.proc = Some((child, std::io::BufWriter::new(stdin)));
        self.send(&LiveCmd::Attach { parent });
    }

    fn send(&mut self, c: &LiveCmd) {
        let Some((_, w)) = self.proc.as_mut() else { return };
        let mut line = serde_json::to_vec(c).unwrap_or_default();
        line.push(b'\n');
        if w.write_all(&line).and_then(|_| w.flush()).is_err() {
            self.fail("Verbindung verloren");
        }
    }

    fn fail(&mut self, why: &str) {
        eprintln!("rivet: eingebettete HTML-Ansicht aus ({why}) – Bild-Darstellung");
        self.failed = true;
        self.ready = false;
        if let Some((mut c, _)) = self.proc.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Ereignisse verarbeiten; liefert angeklickte Links
    pub fn poll(&mut self) -> Vec<String> {
        let evs: Vec<_> = std::mem::take(&mut *self.events.lock().unwrap_or_else(|e| e.into_inner()));
        for e in evs {
            match e {
                LiveEv::Ready => self.ready = true,
                LiveEv::Failed(e) => self.fail(&e),
                LiveEv::Exited => {
                    if !self.failed {
                        self.fail("Hilfsprozess beendet");
                    }
                }
                LiveEv::Hover(u) => self.hover = u,
                LiveEv::Open(u) => self.opened.push(u),
                LiveEv::Focus => self.focus = true,
                LiveEv::Found(n) => self.found = Some(n),
                LiveEv::Cover(img) => self.cover = Some(self.ctx.load_texture("html-standbild", img, TextureOptions::LINEAR)),
                LiveEv::SaveImage(url) => self.save_image(url),
                LiveEv::ImageData(name, data) => self.saves.push((name, data)),
            }
        }
        std::mem::take(&mut self.opened)
    }

    /// In diesem Bild soll die Mail `key` im Bereich `rect` (Punkte) zu sehen sein.
    pub fn show(&mut self, ui: &egui::Ui, key: &Key, rect: egui::Rect, html: impl FnOnce() -> String) {
        let ppp = ui.ctx().pixels_per_point();
        if self.loaded.as_ref().is_none_or(|(k, z)| k != key || (z - ppp).abs() > 0.01) {
            self.send(&LiveCmd::Load { html: html(), remote: key.2, zoom: ppp as f64 });
            self.loaded = Some((key.clone(), ppp));
            self.cover = None;
            self.found = None;
            self.hover = None;
        }
        self.want = Some((rect, ppp));
        // Fläche darunter: weiß bzw. Standbild, solange die Ansicht verdeckt ist
        let p = ui.painter_at(rect);
        p.rect_filled(rect, egui::CornerRadius::same(4), egui::Color32::WHITE);
        if !self.shown {
            if let Some(t) = &self.cover {
                let size = t.resolution_vec2() / ppp;
                p.image(t.id(), egui::Rect::from_min_size(rect.min, size), egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
            }
        }
    }

    /// Am Ende jedes Bildes: Ansicht platzieren, verbergen oder (bei Dialogen) durch ein Standbild ersetzen.
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        if !self.active() {
            return;
        }
        let Some((rect, ppp)) = self.want.take() else {
            if self.shown {
                self.send(&LiveCmd::Hide { cover: false });
                self.shown = false;
                self.sent = None;
            }
            return;
        };
        // liegt ein Fenster, Menü oder Popup von Rivet über der Mail?
        let covered = ctx.memory(|m| {
            m.areas().visible_layer_ids().iter().any(|l| {
                !matches!(l.order, egui::Order::Background | egui::Order::Tooltip | egui::Order::Debug)
                    && m.area_rect(l.id).is_some_and(|r| r.intersects(rect))
            })
        });
        if covered {
            if self.shown {
                self.send(&LiveCmd::Hide { cover: true });
                self.shown = false;
                self.sent = None;
            }
            return;
        }
        let g = [
            (rect.left() * ppp).round() as i32,
            (rect.top() * ppp).round() as i32,
            (rect.width() * ppp).round() as i32,
            (rect.height() * ppp).round() as i32,
        ];
        if !self.shown || self.sent != Some(g) {
            self.send(&LiveCmd::Geom { x: g[0], y: g[1], w: g[2], h: g[3] });
            self.sent = Some(g);
            self.shown = true;
        }
    }

    fn save_image(&mut self, url: String) {
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("data:") {
            if let Some(data) = crate::html::decode_data_url(&url) {
                self.saves.push((image_name(&url, &data), data));
            }
        } else if lower.starts_with("http://") || lower.starts_with("https://") {
            // nur, wenn externe Inhalte für diese Mail freigegeben sind (sonst wäre das Bild gar nicht zu sehen)
            if !self.loaded.as_ref().is_some_and(|(k, _)| k.2) {
                return;
            }
            let (events, ctx) = (self.events.clone(), self.ctx.clone());
            thread::spawn(move || {
                if let Some(data) = crate::images::fetch_url(&url) {
                    events.lock().unwrap_or_else(|e| e.into_inner()).push(LiveEv::ImageData(image_name(&url, &data), data));
                    ctx.request_repaint();
                }
            });
        }
    }

    /// Bilder, die gespeichert werden sollen (Name, Inhalt)
    pub fn take_saves(&mut self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut self.saves)
    }

    pub fn copy(&mut self) {
        self.send(&LiveCmd::Copy);
    }
    pub fn select_all(&mut self) {
        self.send(&LiveCmd::SelectAll);
    }
    pub fn print(&mut self) {
        self.send(&LiveCmd::Print);
    }
    pub fn find(&mut self, text: &str, back: bool) {
        if text.is_empty() {
            self.found = None;
        }
        self.send(&LiveCmd::Find { text: text.to_string(), back });
    }
    pub fn scroll(&mut self, to: &str) {
        self.send(&LiveCmd::Scroll { to: to.to_string() });
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some((mut c, _)) = self.proc.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
