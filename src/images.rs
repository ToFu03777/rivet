//! Bilder für HTML-Mails: dekodieren (und auf Wunsch aus dem Netz laden) im Hintergrund,
//! fertige Bilder als egui-Texturen zwischenspeichern.

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use std::{
    collections::HashMap,
    io::Cursor,
    sync::{
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

/// Höchstens so viele Bytes werden geladen bzw. dekodiert
const MAX_BYTES: u64 = 12 << 20;
/// Größere Bilder werden für die Anzeige verkleinert (spart Grafikspeicher)
const MAX_SIDE: u32 = 1800;
const WORKERS: usize = 4;
const MAX_CACHED: usize = 400;

pub enum State {
    Loading,
    Ready(TextureHandle),
    Failed,
}

pub enum Source {
    Bytes(Arc<Vec<u8>>),
    Url(String),
}

type Done = Arc<Mutex<Vec<(String, Option<ColorImage>)>>>;

pub struct Images {
    map: HashMap<String, State>,
    done: Done,
    jobs: Option<Sender<(String, Source)>>,
    ctx: egui::Context,
}

impl Images {
    pub fn new(ctx: egui::Context) -> Self {
        Images { map: HashMap::new(), done: Arc::default(), jobs: None, ctx }
    }

    /// Fertig dekodierte Bilder als Texturen übernehmen (einmal pro Bild aufrufen).
    pub fn poll(&mut self) {
        let done: Vec<_> = std::mem::take(&mut *self.done.lock().unwrap_or_else(|e| e.into_inner()));
        for (key, img) in done {
            let state = match img {
                Some(img) => State::Ready(self.ctx.load_texture(&key, img, TextureOptions::LINEAR)),
                None => State::Failed,
            };
            self.map.insert(key, state);
        }
    }

    /// Zustand eines Bildes; beim ersten Aufruf wird es im Hintergrund geladen.
    pub fn get(&mut self, key: &str, src: impl FnOnce() -> Source) -> &State {
        if !self.map.contains_key(key) {
            if self.map.len() >= MAX_CACHED {
                self.map.retain(|_, s| matches!(s, State::Loading));
            }
            self.map.insert(key.to_string(), State::Loading);
            let tx = self.jobs.get_or_insert_with(|| spawn_workers(self.done.clone(), self.ctx.clone()));
            let _ = tx.send((key.to_string(), src()));
        }
        &self.map[key]
    }
}

fn spawn_workers(done: Done, ctx: egui::Context) -> Sender<(String, Source)> {
    let (tx, rx) = mpsc::channel::<(String, Source)>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..WORKERS {
        let (rx, done, ctx) = (rx.clone(), done.clone(), ctx.clone());
        let _ = thread::Builder::new().name(format!("bilder-{i}")).spawn(move || {
            let mut agent: Option<ureq::Agent> = None;
            loop {
                let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok((key, src)) = job else { return };
                let img = match src {
                    Source::Bytes(b) => decode(&b),
                    Source::Url(u) => fetch(agent.get_or_insert_with(new_agent), &u).and_then(|b| decode(&b)),
                };
                done.lock().unwrap_or_else(|e| e.into_inner()).push((key, img));
                ctx.request_repaint();
            }
        });
    }
    tx
}

fn new_agent() -> ureq::Agent {
    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(5)
        .user_agent("rivet")
        .build();
    ureq::Agent::new_with_config(cfg)
}

/// Einzelnes Bild aus dem Netz laden (z. B. zum Speichern)
pub fn fetch_url(url: &str) -> Option<Vec<u8>> {
    fetch(&new_agent(), url)
}

fn fetch(agent: &ureq::Agent, url: &str) -> Option<Vec<u8>> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return None;
    }
    let mut resp = agent.get(url).call().ok()?;
    resp.body_mut().with_config().limit(MAX_BYTES).read_to_vec().ok()
}

pub fn decode(bytes: &[u8]) -> Option<ColorImage> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(10_000);
    limits.max_image_height = Some(10_000);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let mut img = reader.decode().ok()?;
    if img.width() > MAX_SIDE || img.height() > MAX_SIDE {
        img = img.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn decode_png_and_garbage() {
        // 1×1 PNG (rot)
        let png: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0, 0x90, 0x77, 0x53, 0xde, 0, 0, 0, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0, 0, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0, 0, 0, 0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let img = super::decode(png).expect("PNG");
        assert_eq!(img.resolution(), [1, 1]);
        assert!(super::decode(b"kein bild").is_none());
        assert!(super::decode(&[]).is_none());
    }
}
